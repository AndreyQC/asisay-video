//! Проверка окна консоли у дочернего процесса (REQ-00013).
//!
//! Приложение собрано как GUI (`windows_subsystem = "windows"`): у него нет
//! своей консоли, поэтому консольный дочерний процесс без `CREATE_NO_WINDOW`
//! получает собственное окно (новый `conhost.exe`).
//!
//! Запуск:
//!   gui_spawn_check plain — дочерний процесс без флага (контроль)
//!   gui_spawn_check flag  — дочерний процесс через `spawn::command`
//!
//! Дочерний процесс живёт ~20 секунд — за это время хост успевает
//! посчитать процессы `conhost.exe`.

#![windows_subsystem = "windows"]

use std::process::{Command, Stdio};
use std::time::Duration;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "flag".to_string());

    // Консольная программа, живущая дольше наблюдения: `ping` без вывода.
    let program = "cmd";
    let args = ["/C", "ping -n 30 127.0.0.1 > nul"];

    let child = if mode == "plain" {
        // Контроль: без флага окна.
        Command::new(program)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    } else {
        // Проверка: флаг подавления окна.
        asisay_video_core::spawn::command(program)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };

    match child {
        Ok(mut child) => {
            std::thread::sleep(Duration::from_secs(20));
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(error) => {
            let _ = error;
        }
    }
}
