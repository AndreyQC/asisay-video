//! Локальная потоковая отдача исходной записи для воспроизведения (REQ-00019).
//!
//! Видео в UI нет физически: медиапоток по CSP не разрешён, кадр сцены
//! отдаётся как data-URL. Для воспроизведения нужен локальный источник
//! **с поддержкой range-запросов** — без них перемотка перечитывает файл
//! целиком.
//!
//! Почему не протокол приложения: Tauri собирает тело ответа такого
//! протокола в памяти целиком и на главном потоке копирует его ещё раз, а
//! WebView2 забирает тело у приложения тоже целиком. На записи 1,83 ГБ
//! клиентская библиотека WebView2 падает на таком теле (исключение
//! `0xE0000008`, `STATUS_INFO_LENGTH_MISMATCH`) — приложение закрывается
//! молча. Укоротить ответ нельзя: Chromium считает ответ, не дошедший до
//! конца ресурса, сбоем и повторяет его не более 30 раз подряд.
//!
//! Поэтому запись отдаёт небольшой сервер на `127.0.0.1`: он читает файл с
//! диска и пишет его в соединение порциями — объём в памяти не зависит от
//! размера записи, а Chromium идёт обычным для HTTP путём с диапазонами.
//! Внешняя сеть не используется: сервер принимает соединения только с этой
//! машины.
//!
//! Доступ — только у страницы приложения: порт назначает система, адрес
//! записи содержит случайный токен сеанса, а заголовок `Host` сверяется с
//! адресом сервера.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Предел заголовков запроса: медиазагрузчик Chromium присылает меньше килобайта.
const MAX_HEAD: usize = 8 * 1024;

/// Порция чтения файла в соединение.
const BLOCK: usize = 64 * 1024;

/// Ожидание собеседника на сокете: соединение без обмена закрывается.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Отдаёмая запись.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    /// Путь к файлу записи на диске.
    pub path: PathBuf,
    /// Размер файла, байт.
    pub size: u64,
    /// Тип содержимого по расширению файла.
    pub mime: String,
}

impl MediaFile {
    /// Описать запись по файлу: путь, размер и тип содержимого.
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let size = std::fs::metadata(&path)
            .map_err(|e| format!("файл не прочитан: {}: {e}", path.display()))?
            .len();
        let mime = mime_for(&path);
        Ok(Self { path, size, mime })
    }
}

/// Потоковый сервер одного файла на `127.0.0.1` (REQ-00019).
pub struct MediaServer {
    /// Порт, назначенный системой.
    port: u16,
    /// Случайный токен сеанса — часть адреса записи.
    token: String,
    /// Подключённая запись и номер её поколения.
    slot: Arc<Mutex<Slot>>,
}

/// Состояние отдачи: какая запись подключена.
#[derive(Default)]
struct Slot {
    file: Option<Arc<MediaFile>>,
    generation: u64,
}

impl MediaServer {
    /// Запустить сервер на случайном порту. `None` — порт не получен,
    /// воспроизведение недоступно, остальные функции работают.
    pub fn start() -> Option<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        let server = Self {
            port,
            token: random_token(),
            slot: Arc::new(Mutex::new(Slot::default())),
        };

        let slot = Arc::clone(&server.slot);
        let token = server.token.clone();
        let authority = format!("127.0.0.1:{port}");
        std::thread::Builder::new()
            .name("media-stream".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    let slot = Arc::clone(&slot);
                    let token = token.clone();
                    let authority = authority.clone();
                    // Одно соединение — один поток; Chromium открывает их мало,
                    // а соединение без обмена закрывается по таймауту.
                    let _ = std::thread::Builder::new()
                        .name("media-conn".into())
                        .spawn(move || serve_connection(stream, slot, &token, &authority));
                }
            })
            .ok()?;
        Some(server)
    }

    /// Подключить запись. Адрес записи меняется с каждым подключением —
    /// плеер перезагружает источник, даже если файл лежит там же.
    pub fn set_source(&self, path: PathBuf) -> Result<(), String> {
        let file = Arc::new(MediaFile::open(path)?);
        let mut slot = self.lock_slot()?;
        slot.generation += 1;
        slot.file = Some(file);
        Ok(())
    }

    /// Отключить запись: источник больше не отдаётся.
    pub fn clear(&self) -> Result<(), String> {
        self.lock_slot()?.file = None;
        Ok(())
    }

    /// Адрес записи для `<video>`; пусто — сервер не запущен.
    pub fn url(&self) -> String {
        let generation = self.slot.lock().map(|slot| slot.generation).unwrap_or_default();
        format!(
            "http://127.0.0.1:{}/{}/video?v={generation}",
            self.port, self.token
        )
    }

    fn lock_slot(&self) -> Result<MutexGuard<'_, Slot>, String> {
        self.slot.lock().map_err(|_| "состояние отдачи занято".to_string())
    }
}

/// Случайный токен сеанса: два ключа хешера, которые стандартная библиотека
/// берёт у системы, — 128 бит непредсказуемости без новых зависимостей.
fn random_token() -> String {
    let mut parts = Vec::with_capacity(2);
    for _ in 0..2 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(0);
        parts.push(format!("{:016x}", hasher.finish()));
    }
    parts.concat()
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

/// Диапазон запроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    /// Весь файл: диапазона нет или он не разобран.
    Whole,
    /// Отрезок `[start, end]` включительно.
    Bytes(u64, u64),
    /// Диапазон за пределами записи.
    Unsatisfiable,
}

/// Разобрать заголовок `Range: bytes=…` в границы отрезка.
///
/// Поддерживаются обе формы: `bytes=100-200` и `bytes=-100` (последние сто
/// байт). Не разобранный диапазон игнорируется — отдаётся весь файл; запрос
/// за пределами записи даёт [`Span::Unsatisfiable`] (`416`).
fn span_for(value: &str, size: u64) -> Span {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Span::Whole;
    };
    // Несколько диапазонов за раз не поддерживаются — отдаётся весь файл.
    if spec.contains(',') {
        return Span::Whole;
    }
    let (start, end) = spec.split_once('-').unwrap_or((spec, ""));
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        // `bytes=-N` — последние N байт файла.
        let Ok(suffix) = end.parse::<u64>() else {
            return Span::Whole;
        };
        if suffix == 0 || size == 0 {
            return Span::Unsatisfiable;
        }
        let length = suffix.min(size);
        return Span::Bytes(size - length, size - 1);
    }
    let Ok(start) = start.parse::<u64>() else {
        return Span::Whole;
    };
    if start >= size {
        return Span::Unsatisfiable;
    }
    // Конец не задан — до конца файла; заданный приводится к размеру файла.
    let end = match end {
        "" => size - 1,
        text => match text.parse::<u64>() {
            Ok(number) if number >= start => number.min(size - 1),
            _ => return Span::Whole,
        },
    };
    Span::Bytes(start, end)
}

/// Запрос: метод, адрес и заголовки, которые нужны отдаче.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    target: String,
    host: Option<String>,
    range: Option<String>,
}

/// Прочитать заголовки запроса до пустой строки.
fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        head.extend_from_slice(&buffer[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(head).ok();
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    }
}

fn parse_request(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let mut request = Request {
        method,
        target,
        host: None,
        range: None,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "host" => request.host = Some(value.to_string()),
            "range" => request.range = Some(value.to_string()),
            _ => {}
        }
    }
    Some(request)
}

/// Тело ответа.
#[derive(Debug, PartialEq, Eq)]
enum Body {
    /// Только заголовки.
    Empty,
    /// Пояснение текстом.
    Text(String),
    /// Часть файла: начало и длина.
    File { start: u64, length: u64 },
}

/// Ответ сервера.
#[derive(Debug, PartialEq, Eq)]
struct Response {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Body,
}

impl Response {
    /// Пояснение текстом.
    fn text(status: u16, reason: &'static str, message: &str) -> Self {
        Self {
            status,
            reason,
            headers: vec![
                ("Content-Type", "text/plain; charset=utf-8".to_string()),
                ("Content-Length", message.len().to_string()),
            ],
            body: Body::Text(message.to_string()),
        }
    }
}

/// Собрать ответ на запрос записи.
fn respond(request: &Request, file: Option<&MediaFile>, token: &str, authority: &str) -> Response {
    // Страница другого происхождения не знает токена, а чужой `Host` означает
    // подмену имени — обоим запись не отдаём.
    if !request
        .host
        .as_deref()
        .is_some_and(|host| host.eq_ignore_ascii_case(authority))
    {
        return Response::text(403, "Forbidden", "запись отдаётся только приложению");
    }
    let expected = format!("/{token}/video");
    if request.target.split(['?', '#']).next() != Some(expected.as_str()) {
        return Response::text(404, "Not Found", "запись не выбрана");
    }
    let Some(file) = file else {
        return Response::text(404, "Not Found", "запись не выбрана");
    };
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        return Response::text(405, "Method Not Allowed", "запись отдаётся методами GET и HEAD");
    }

    // `(статус, пояснение, начало тела, длина тела, конец для Content-Range)`.
    let (status, reason, start, length, end) = match request.range.as_deref() {
        Some(value) => match span_for(value, file.size) {
            Span::Whole => whole(file.size),
            Span::Bytes(start, end) => (206, "Partial Content", start, end - start + 1, Some(end)),
            Span::Unsatisfiable => {
                return Response {
                    status: 416,
                    reason: "Range Not Satisfiable",
                    headers: vec![
                        ("Content-Type", "text/plain; charset=utf-8".to_string()),
                        ("Content-Range", format!("bytes */{}", file.size)),
                        ("Content-Length", "0".to_string()),
                    ],
                    body: Body::Empty,
                }
            }
        },
        None => whole(file.size),
    };
    let mut headers = vec![
        ("Content-Type", file.mime.clone()),
        ("Accept-Ranges", "bytes".to_string()),
        ("Content-Length", length.to_string()),
        // Запись не копируется в кеш WebView2: гигабайты на диске ни к чему.
        ("Cache-Control", "no-store".to_string()),
    ];
    if let Some(end) = end {
        headers.push(("Content-Range", format!("bytes {start}-{end}/{}", file.size)));
    }
    Response {
        status,
        reason,
        headers,
        body: Body::File { start, length },
    }
}

/// Весь файл: `200`, тело от первого байта; пустая запись — пустое тело.
fn whole(size: u64) -> (u16, &'static str, u64, u64, Option<u64>) {
    (200, "OK", 0, size, None)
}

/// Отдать один запрос: прочитать заголовки, собрать ответ, отправить.
fn serve_connection(mut stream: TcpStream, slot: Arc<Mutex<Slot>>, token: &str, authority: &str) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Some(request) = read_head(&mut stream).and_then(|head| parse_request(&head)) else {
        return;
    };
    let file = slot.lock().ok().and_then(|slot| slot.file.clone());
    let response = respond(&request, file.as_deref(), token, authority);
    let _ = send(&mut stream, &response, file.as_deref(), request.method == "HEAD");
}

/// Отправить ответ: заголовки, затем тело — файл пишется порциями.
fn send(
    stream: &mut TcpStream,
    response: &Response,
    file: Option<&MediaFile>,
    head_only: bool,
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if head_only {
        return Ok(());
    }
    match &response.body {
        Body::Empty => Ok(()),
        Body::Text(text) => stream.write_all(text.as_bytes()),
        Body::File { start, length } => {
            let Some(file) = file else {
                return Ok(());
            };
            let mut file = std::fs::File::open(&file.path)?;
            file.seek(SeekFrom::Start(*start))?;
            let mut buffer = vec![0u8; BLOCK];
            let mut remaining = *length;
            while remaining > 0 {
                let want = (remaining as usize).min(BLOCK);
                let read = file.read(&mut buffer[..want])?;
                if read == 0 {
                    break;
                }
                // Клиент закрыл соединение (отменил запрос при перемотке) —
                // запись больше не читается.
                if stream.write_all(&buffer[..read]).is_err() {
                    break;
                }
                remaining -= read as u64;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Каталог во временном месте и файл записи в нём.
    struct Clip {
        dir: PathBuf,
        server: MediaServer,
    }

    impl Clip {
        /// Запись `content`, подключённая к серверу.
        fn new(tag: &str, content: &[u8]) -> Self {
            let dir = std::env::temp_dir().join(format!("asisay-media-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("каталог");
            let path = dir.join("clip.mp4");
            std::fs::write(&path, content).expect("файл");
            let server = MediaServer::start().expect("сервер");
            server.set_source(path).expect("запись");
            Self { dir, server }
        }

        /// Адрес записи для запроса: путь с токеном, без схемы и порта.
        fn target(&self) -> String {
            let url = self.server.url();
            format!("/{}", url.splitn(4, '/').nth(3).expect("адрес записи"))
        }

        /// Отправить запрос и прочитать ответ целиком.
        fn fetch_bytes(&self, method: &str, target: Option<&str>, host: Option<&str>, range: Option<&str>) -> Vec<u8> {
            let mut stream = TcpStream::connect(("127.0.0.1", self.server.port)).expect("соединение");
            stream.set_read_timeout(Some(Duration::from_secs(10))).expect("таймаут");
            let own_target = self.target();
            let target = target.unwrap_or(&own_target);
            let mut request = format!("{method} {target} HTTP/1.1\r\n");
            let host = host.map_or_else(|| format!("127.0.0.1:{}", self.server.port), str::to_string);
            request.push_str(&format!("Host: {host}\r\n"));
            if let Some(range) = range {
                request.push_str(&format!("Range: {range}\r\n"));
            }
            request.push_str("\r\n");
            stream.write_all(request.as_bytes()).expect("запрос");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).expect("ответ");
            response
        }

        /// То же текстом — для ответов с пояснением.
        fn fetch(&self, method: &str, target: Option<&str>, host: Option<&str>, range: Option<&str>) -> String {
            String::from_utf8(self.fetch_bytes(method, target, host, range)).expect("ответ в UTF-8")
        }
    }

    impl Drop for Clip {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Тело ответа — всё, что после пустой строки (в теле она может встретиться).
    fn body(response: &str) -> &str {
        response.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or("")
    }

    /// То же для ответа в байтах.
    fn body_bytes(response: &[u8]) -> &[u8] {
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("конец заголовков");
        &response[split + 4..]
    }

    #[test]
    fn mime_is_taken_from_the_extension() {
        assert_eq!(mime_for(Path::new("a.mp4")), "video/mp4");
        assert_eq!(mime_for(Path::new("a.MOV")), "video/quicktime");
        assert_eq!(mime_for(Path::new("a.mkv")), "video/x-matroska");
        assert_eq!(mime_for(Path::new("a.bin")), "application/octet-stream");
    }

    #[test]
    fn range_header_is_parsed() {
        assert_eq!(span_for("bytes=100-200", 1000), Span::Bytes(100, 200));
        assert_eq!(span_for("bytes=100-", 1000), Span::Bytes(100, 999));
        assert_eq!(span_for("bytes=0-0", 1000), Span::Bytes(0, 0));
        // Последние 50 байт.
        assert_eq!(span_for("bytes=-50", 1000), Span::Bytes(950, 999));
        // Конец приводится к размеру файла.
        assert_eq!(span_for("bytes=900-5000", 1000), Span::Bytes(900, 999));
        // За пределами записи — 416; не разобранное — весь файл.
        assert_eq!(span_for("bytes=1500-1600", 1000), Span::Unsatisfiable);
        assert_eq!(span_for("bytes=-0", 1000), Span::Unsatisfiable);
        assert_eq!(span_for("bytes=0-", 0), Span::Unsatisfiable);
        assert_eq!(span_for("bytes=200-100", 1000), Span::Whole);
        assert_eq!(span_for("bytes=0-1,5-9", 1000), Span::Whole);
        assert_eq!(span_for("items=1-2", 1000), Span::Whole);
        assert_eq!(span_for("bytes=abc", 1000), Span::Whole);
    }

    #[test]
    fn whole_file_is_served_without_a_range() {
        let clip = Clip::new("whole", b"0123456789");
        let response = clip.fetch("GET", None, None, None);
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("Content-Type: video/mp4\r\n"));
        assert!(response.contains("Accept-Ranges: bytes\r\n"));
        assert!(response.contains("Content-Length: 10\r\n"));
        assert!(response.contains("Cache-Control: no-store\r\n"));
        assert_eq!(body(&response), "0123456789");
    }

    #[test]
    fn range_gets_partial_content_with_the_span() {
        let clip = Clip::new("range", b"0123456789");
        let response = clip.fetch("GET", None, None, Some("bytes=2-5"));
        assert!(response.starts_with("HTTP/1.1 206 Partial Content\r\n"), "{response}");
        assert!(response.contains("Content-Range: bytes 2-5/10\r\n"));
        assert!(response.contains("Content-Length: 4\r\n"));
        assert_eq!(body(&response), "2345");
    }

    #[test]
    fn open_ended_and_suffix_ranges_run_to_the_end() {
        let clip = Clip::new("tail", b"0123456789");
        let response = clip.fetch("GET", None, None, Some("bytes=8-"));
        assert!(response.contains("Content-Range: bytes 8-9/10\r\n"), "{response}");
        assert_eq!(body(&response), "89");
        let response = clip.fetch("GET", None, None, Some("bytes=-4"));
        assert!(response.contains("Content-Range: bytes 6-9/10\r\n"), "{response}");
        assert_eq!(body(&response), "6789");
    }

    #[test]
    fn out_of_range_is_416() {
        let clip = Clip::new("range416", b"0123456789");
        let response = clip.fetch("GET", None, None, Some("bytes=1500-"));
        assert!(response.starts_with("HTTP/1.1 416 Range Not Satisfiable\r\n"), "{response}");
        assert!(response.contains("Content-Range: bytes */10\r\n"));
        assert_eq!(body(&response), "");
    }

    #[test]
    fn head_carries_headers_without_body() {
        let clip = Clip::new("head", b"0123456789");
        let response = clip.fetch("HEAD", None, None, Some("bytes=0-"));
        assert!(response.starts_with("HTTP/1.1 206 Partial Content\r\n"), "{response}");
        assert!(response.contains("Content-Length: 10\r\n"));
        assert!(response.ends_with("\r\n\r\n"));
    }

    #[test]
    fn foreign_address_host_and_method_are_refused() {
        let clip = Clip::new("refuse", b"0123456789");
        // Чужой адрес записи: токен не угадан.
        let response = clip.fetch("GET", Some("/0/video"), None, None);
        assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"), "{response}");
        // Чужой `Host`: имя подменено.
        let response = clip.fetch("GET", None, Some("evil.example"), None);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{response}");
        // Метод, которым запись не отдают.
        let response = clip.fetch("POST", None, None, None);
        assert!(response.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"), "{response}");
    }

    #[test]
    fn disconnected_recording_is_not_served() {
        let clip = Clip::new("cleared", b"0123456789");
        clip.server.clear().expect("отключение");
        let response = clip.fetch("GET", None, None, None);
        assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"), "{response}");
    }

    #[test]
    fn url_changes_with_each_attached_recording() {
        let clip = Clip::new("url", b"0123456789");
        let first = clip.server.url();
        clip.server.set_source(clip.dir.join("clip.mp4")).expect("запись");
        let second = clip.server.url();
        assert!(first.starts_with(&format!("http://127.0.0.1:{}/{}/video?v=", clip.server.port, clip.server.token)));
        assert_ne!(first, second, "адрес меняется даже для того же файла");
    }

    #[test]
    fn file_larger_than_one_block_is_streamed_whole() {
        // Три полные порции и хвост: содержимое восстанавливается побайтно.
        let content: Vec<u8> = (0..3 * BLOCK as u64 + 100).map(|index| (index % 251) as u8).collect();
        let clip = Clip::new("big", &content);
        let response = clip.fetch_bytes("GET", None, None, None);
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        let head = String::from_utf8_lossy(&response[..response.len() - content.len()]).into_owned();
        assert!(head.contains(&format!("Content-Length: {}\r\n", content.len())));
        assert_eq!(body_bytes(&response), content.as_slice());
        // Порция из середины тоже читается с того места, где начинается.
        let start = BLOCK as u64 + 17;
        let response = clip.fetch_bytes("GET", None, None, Some(&format!("bytes={start}-")));
        assert!(String::from_utf8_lossy(&response[..64]).contains("206 Partial Content"));
        assert_eq!(body_bytes(&response), &content[start as usize..]);
    }
}
