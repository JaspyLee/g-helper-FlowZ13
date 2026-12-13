use chrono::Local;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

const MAX_LOG_LINES: usize = 500;

struct LogState {
    lines: VecDeque<String>,
    file_path: Option<PathBuf>,
}

static LOGGER: OnceLock<Mutex<LogState>> = OnceLock::new();

fn state() -> &'static Mutex<LogState> {
    LOGGER.get_or_init(|| {
        let file_path = app_data_dir().map(|dir| {
            let _ = fs::create_dir_all(&dir);
            dir.join("log.txt")
        });

        // Truncate log if it exceeds 512 KB
        if let Some(ref p) = file_path {
            if let Ok(meta) = fs::metadata(p) {
                if meta.len() > 512 * 1024 {
                    let _ = fs::write(p, "");
                }
            }
        }

        Mutex::new(LogState {
            lines: VecDeque::with_capacity(MAX_LOG_LINES),
            file_path,
        })
    })
}

pub fn app_data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("GHelper-X3D"))
}

pub fn log_line(msg: impl AsRef<str>) {
    let ts = Local::now().format("%H:%M:%S");
    let formatted = format!("[{ts}] {}", msg.as_ref());

    let mut guard = state().lock();
    if guard.lines.len() >= MAX_LOG_LINES {
        guard.lines.pop_front();
    }
    guard.lines.push_back(formatted.clone());

    if let Some(ref path) = guard.file_path {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{formatted}");
        }
    }
}

pub fn recent_lines() -> Vec<String> {
    state().lock().lines.iter().cloned().collect()
}

pub fn clear() {
    state().lock().lines.clear();
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::logger::log_line(format!($($arg)*))
    };
}
