//! Запуск внешних процессов без всплывающих окон консоли (REQ-00013).
//!
//! Ядро зовёт FFmpeg (`ffmpeg`, `ffprobe`) как дочерние процессы. На Windows
//! консольная программа, запущенная из GUI-приложения, открывает отдельное
//! окно консоли — пользователь видит «всплывающие окна терминала» на каждый
//! вызов. Флаг `CREATE_NO_WINDOW` подавляет создание окна: процесс работает
//! молча, а ход работы показывают прогресс и строка статуса (REQ-00013).
//!
//! На других платформах поведение не меняется.

use std::process::Command;

/// Флаг Windows `CREATE_NO_WINDOW` — процесс не создаёт окно консоли.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Команда запуска внешней программы без окна консоли.
///
/// Использовать вместо `Command::new` для всех внешних программ ядра:
/// так окно консоли не появляется ни в CLI, ни в UI.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_runs_and_captures_output() {
        // Команда собирается и запускается: флаг окна не должен ломать запуск.
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("cmd", &["/C", "echo asisay"])
        } else {
            ("sh", &["-c", "echo asisay"])
        };
        let output = command(program)
            .args(args)
            .output()
            .expect("процесс запущен");
        assert!(output.status.success(), "процесс завершился успешно");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("asisay"),
            "вывод процесса получен"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_flag_value_is_create_no_window() {
        // 0x08000000 — CREATE_NO_WINDOW из windows.h.
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }
}
