//! Локальная отдача исходной записи для воспроизведения (REQ-00019).
//!
//! Видео в UI нет физически: медиапоток по CSP не разрешён, кадр сцены
//! отдаётся как data-URL. Для воспроизведения нужен локальный протокол
//! приложения **с поддержкой range-запросов** — без них перемотка
//! перечитывает файл целиком (192 МБ на эталонной записи).
//!
//! Протокол отдаёт файл как есть, без перекодирования: неподдерживаемый
//! кодек — понятное сообщение в интерфейсе, а не падение.
//!
//! Адрес протокола различается по платформам:
//!
//! - Windows и Android: `http://media.localhost/video` — WebView2 знает
//!   нестандартные схемы только через такой обходной адрес;
//! - остальные: `media://localhost/video`.
//!
//! Схема ответа — `video/mp4` и подобные по расширению файла.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use tauri::http::{header, Request, Response, StatusCode};

/// Имя схемы протокола.
pub const SCHEME: &str = "media";

/// Путь внутри протокола, по которому отдаётся запись.
pub const VIDEO_PATH: &str = "/video";

/// Запись, которую отдаёт протокол.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSource {
    /// Путь к файлу записи на диске.
    pub path: PathBuf,
    /// Размер файла, байт.
    pub size: u64,
    /// Тип содержимого по расширению файла.
    pub mime: String,
}

impl MediaSource {
    /// Описать запись по файлу: путь, размер и тип содержимого.
    pub fn new(path: PathBuf) -> Result<Self, String> {
        let size = std::fs::metadata(&path)
            .map_err(|e| format!("файл не прочитан: {}: {e}", path.display()))?
            .len();
        let mime = mime_for(&path);
        Ok(Self { path, size, mime })
    }
}

/// Базовый адрес протокола для текущей платформы.
pub fn base_url() -> String {
    if cfg!(any(target_os = "windows", target_os = "android")) {
        // WebView2 знает нестандартные схемы только через такой обходной
        // адрес; обработчик запроса всё равно получает путь протокола.
        format!("http://{SCHEME}.localhost")
    } else {
        format!("{SCHEME}://localhost")
    }
}

/// Полный адрес записи для `<video>`.
pub fn video_url() -> String {
    format!("{}{VIDEO_PATH}", base_url())
}

/// Тип содержимого по расширению файла.
pub fn mime_for(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Разобрать заголовок `Range: bytes=…` в границы отрезка.
///
/// Поддерживаются обе формы: `bytes=100-200` и `bytes=-100` (последние
/// сто байт). Границы приводятся к размеру файла: запрос за пределами файла
/// не приводит к ошибке — отдаётся весь остаток.
pub fn parse_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if size == 0 {
        return None;
    }
    let mut parts = spec.splitn(2, '-');
    let start = parts.next()?.trim();
    let end = parts.next().unwrap_or("").trim();

    if start.is_empty() {
        // `bytes=-N` — последние N байт файла.
        let suffix: u64 = end.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let length = suffix.min(size);
        return Some((size - length, size - 1));
    }

    let start: u64 = start.parse().ok()?;
    if start >= size {
        return None;
    }
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

/// Ответ «запись не выбрана» или «файл недоступен».
pub fn error_response(message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(message.as_bytes().to_vec())
        .expect("ответ собран")
}

/// Отдать запись по запросу.
///
/// Запрос с заголовком `Range` получает частичный ответ `206` с границей
/// `Content-Range` — так перемотка не перечитывает файл целиком. Запрос без
/// `Range` получает весь файл ответом `200`.
pub fn serve(source: &MediaSource, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_range(value, source.size));

    let mut file = match File::open(&source.path) {
        Ok(file) => file,
        Err(error) => {
            return error_response(&format!("запись недоступна: {error}"));
        }
    };

    let Some((start, end)) = range else {
        let mut body = Vec::with_capacity(source.size as usize);
        if let Err(error) = file.read_to_end(&mut body) {
            return error_response(&format!("запись не прочитана: {error}"));
        }
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, source.mime.clone())
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, source.size)
            .body(body)
            .expect("ответ собран");
    };

    let length = end - start + 1;
    if let Err(error) = file.seek(SeekFrom::Start(start)) {
        return error_response(&format!("запись не перемотана: {error}"));
    }
    let mut body = vec![0u8; length as usize];
    if let Err(error) = file.read_exact(&mut body) {
        return error_response(&format!("запись не прочитана: {error}"));
    }

    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, source.mime.clone())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length)
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", source.size),
        )
        .body(body)
        .expect("ответ собран")
}

/// Ответ на служебный запрос (HEAD): заголовки без тела.
pub fn head_response(source: &MediaSource) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, source.mime.clone())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, source.size)
        .body(Vec::new())
        .expect("ответ собран")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_depends_on_the_platform() {
        let url = base_url();
        if cfg!(any(target_os = "windows", target_os = "android")) {
            assert_eq!(url, "http://media.localhost");
        } else {
            assert_eq!(url, "media://localhost");
        }
        assert_eq!(video_url(), format!("{}{VIDEO_PATH}", base_url()));
    }

    #[test]
    fn mime_is_taken_from_the_extension() {
        assert_eq!(mime_for(Path::new("a.mp4")), "video/mp4");
        assert_eq!(mime_for(Path::new("a.MOV")), "video/quicktime");
        assert_eq!(mime_for(Path::new("a.mkv")), "video/x-matroska");
        assert_eq!(mime_for(Path::new("a.bin")), "application/octet-stream");
    }

    #[test]
    fn range_is_parsed() {
        assert_eq!(parse_range("bytes=100-200", 1000), Some((100, 200)));
        assert_eq!(parse_range("bytes=100-", 1000), Some((100, 999)));
        assert_eq!(parse_range("bytes=0-0", 1000), Some((0, 0)));
        // Последние 50 байт.
        assert_eq!(parse_range("bytes=-50", 1000), Some((950, 999)));
        // Границы приводятся к размеру файла.
        assert_eq!(parse_range("bytes=900-5000", 1000), Some((900, 999)));
        // За пределами файла — отрезка нет.
        assert_eq!(parse_range("bytes=1500-1600", 1000), None);
        assert_eq!(parse_range("items=1-2", 1000), None);
        assert_eq!(parse_range("bytes=abc", 1000), None);
    }

    #[test]
    fn partial_content_carries_the_range_header() {
        let dir = std::env::temp_dir().join(format!("asisay-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("каталог");
        let path = dir.join("clip.mp4");
        std::fs::write(&path, b"0123456789").expect("файл");
        let source = MediaSource::new(path).expect("источник");
        assert_eq!(source.size, 10);

        let request = Request::builder()
            .uri("/video")
            .header(header::RANGE, "bytes=2-5")
            .body(Vec::new())
            .expect("запрос");
        let response = serve(&source, &request);
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 2-5/10"
        );
        assert_eq!(response.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
        assert_eq!(response.body().as_slice(), b"2345");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn whole_file_is_served_without_a_range_header() {
        let dir = std::env::temp_dir().join(format!("asisay-media-b-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("каталог");
        let path = dir.join("clip.mp4");
        std::fs::write(&path, b"0123456789").expect("файл");
        let source = MediaSource::new(path).expect("источник");

        let request = Request::builder()
            .uri("/video")
            .body(Vec::new())
            .expect("запрос");
        let response = serve(&source, &request);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body().as_slice(), b"0123456789");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
