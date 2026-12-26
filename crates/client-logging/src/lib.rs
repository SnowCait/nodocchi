use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

pub const DEFAULT_CONSOLE_FILTER: &str = "info";
pub const INVESTIGATION_FILE_FILTER: &str = "info,\
    bot_core::agent_decision=debug,\
    bot_core::push_pull=debug,\
    bot_core::discard_selection=trace,\
    bot_core::defense=trace";

#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    #[error("failed to open log file {path}: {source}")]
    OpenLogFile {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub fn open_log_file(path: &Path) -> Result<File, LoggingError> {
    File::options()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| LoggingError::OpenLogFile {
            path: path.to_path_buf(),
            source,
        })
}

fn date_directory(base: &Path, date: time::Date) -> io::Result<PathBuf> {
    let directory = base.join(format!(
        "{:04}{:02}{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    ));
    std::fs::create_dir_all(&directory).map_err(|error| {
        io::Error::new(error.kind(), format!("{}: {error}", directory.display()))
    })?;
    Ok(directory)
}

/// 現在のローカル日付の保存先を作り、失敗時は警告して保存を見送る。
pub fn local_date_directory(base: &Path) -> Option<PathBuf> {
    let date = match time::OffsetDateTime::now_local() {
        Ok(now) => now.date(),
        Err(error) => {
            eprintln!("WARN game output disabled: cannot determine local date: {error}");
            return None;
        }
    };
    match date_directory(base, date) {
        Ok(directory) => Some(directory),
        Err(error) => {
            eprintln!("WARN game output disabled: cannot create {error}");
            None
        }
    }
}

#[derive(Clone, Default)]
pub struct FileControl(Arc<Mutex<Option<NonBlocking>>>);

impl FileControl {
    pub fn writer(&self) -> RoutedWriter {
        RoutedWriter(self.0.lock().unwrap().clone())
    }

    pub fn start(&self, path: &Path) -> Option<FileGuard> {
        match open_log_file(path) {
            Ok(file) => {
                let (writer, guard) =
                    tracing_appender::non_blocking(FailClosed::new(file, path, "log"));
                *self.0.lock().unwrap() = Some(writer);
                Some(FileGuard {
                    control: self.clone(),
                    _guard: guard,
                })
            }
            Err(error) => {
                eprintln!("WARN log output disabled: {error}");
                None
            }
        }
    }
}

pub struct FileGuard {
    control: FileControl,
    _guard: WorkerGuard,
}
impl Drop for FileGuard {
    fn drop(&mut self) {
        *self.control.0.lock().unwrap() = None;
    }
}

pub struct RoutedWriter(pub Option<NonBlocking>);
impl Write for RoutedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Some(writer) => writer.write(buf),
            None => Ok(buf.len()),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.0 {
            Some(writer) => writer.flush(),
            None => Ok(()),
        }
    }
}

pub struct FailClosed<W> {
    writer: Option<W>,
    path: PathBuf,
    label: &'static str,
}

impl<W> FailClosed<W> {
    pub fn new(writer: W, path: &Path, label: &'static str) -> Self {
        Self {
            writer: Some(writer),
            path: path.to_path_buf(),
            label,
        }
    }
}

impl<W: Write> Write for FailClosed<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(writer) = self.writer.as_mut() else {
            return Ok(buf.len());
        };
        match writer.write(buf) {
            Ok(size) => Ok(size),
            Err(error) => {
                eprintln!(
                    "WARN {} output disabled for {}: {}",
                    self.label,
                    self.path.display(),
                    error
                );
                self.writer = None;
                Ok(buf.len())
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(writer) = self.writer.as_mut()
            && let Err(error) = writer.flush()
        {
            eprintln!(
                "WARN {} output disabled for {}: {}",
                self.label,
                self.path.display(),
                error
            );
            self.writer = None;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterPolicy {
    pub console: String,
    pub file: Option<String>,
}

// 環境変数の読み取りとは分離し、明示 RUST_LOG と file の有無だけから各 layer の policy を決める。
// RUST_LOG があれば preset を足さず、console / file の両方で同じ明示値を source of truth にする。
pub fn resolve_filter_policy(rust_log: Option<&str>, has_log_file: bool) -> FilterPolicy {
    let console = rust_log.unwrap_or(DEFAULT_CONSOLE_FILTER).to_string();
    let file = has_log_file.then(|| rust_log.unwrap_or(INVESTIGATION_FILE_FILTER).to_string());
    FilterPolicy { console, file }
}

pub fn env_filter(directives: &str) -> EnvFilter {
    EnvFilter::try_new(directives).unwrap_or_else(|_| EnvFilter::new(DEFAULT_CONSOLE_FILTER))
}

/// コンソールと、対局中のみ有効になるファイル出力を初期化する。
pub fn init(has_log_dir: bool) -> FileControl {
    let rust_log = std::env::var("RUST_LOG").ok();
    let policy = resolve_filter_policy(rust_log.as_deref(), has_log_dir);
    let control = FileControl::default();
    let subscriber =
        tracing_subscriber::registry().with(fmt::layer().with_filter(env_filter(&policy.console)));
    if let Some(file_filter) = policy.file {
        let file = control.clone();
        subscriber
            .with(
                fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || file.writer())
                    .with_filter(env_filter(&file_filter)),
            )
            .init();
    } else {
        subscriber.init();
    }
    control
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month, OffsetDateTime};

    #[test]
    fn date_directory_formats_date_and_creates_nested_directory() {
        let base = std::env::temp_dir().join(format!("client-logging-date-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let date = Date::from_calendar_date(2026, Month::January, 2).unwrap();
        let directory = date_directory(&base.join("nested"), date).unwrap();
        assert_eq!(directory, base.join("nested/20260102"));
        assert!(directory.is_dir());
        assert_eq!(
            date_directory(&base.join("nested"), date).unwrap(),
            directory
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn local_date_directory_uses_current_local_date_and_handles_creation_failure() {
        let base =
            std::env::temp_dir().join(format!("client-logging-local-date-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let before = OffsetDateTime::now_local()
            .unwrap()
            .date()
            .to_string()
            .replace('-', "");
        let directory = local_date_directory(&base).unwrap();
        let after = OffsetDateTime::now_local()
            .unwrap()
            .date()
            .to_string()
            .replace('-', "");
        assert!(directory == base.join(before) || directory == base.join(after));
        assert!(directory.is_dir());
        let blocked = base.join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        assert!(local_date_directory(&blocked).is_none());
        std::fs::remove_dir_all(base).unwrap();
    }
}
