use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

const DEFAULT_CONSOLE_FILTER: &str = "info";
const INVESTIGATION_FILE_FILTER: &str = "info,\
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

fn game_path(base: &Path, id: &str, now: time::OffsetDateTime) -> io::Result<PathBuf> {
    let date = now.date();
    let directory = base.join(format!(
        "{:04}{:02}{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    ));
    std::fs::create_dir_all(&directory).map_err(|error| {
        io::Error::new(error.kind(), format!("{}: {error}", directory.display()))
    })?;
    Ok(directory.join(format!(
        "{:02}{:02}{:02}_{id}",
        now.hour(),
        now.minute(),
        now.second()
    )))
}

/// 現在のローカル日時から対局の保存先接頭辞を作る。
pub fn local_game_path(base: &Path, id: &str) -> Option<PathBuf> {
    let now = match time::OffsetDateTime::now_local() {
        Ok(now) => now,
        Err(error) => {
            eprintln!("WARN game output disabled: cannot determine local date and time: {error}");
            return None;
        }
    };
    match game_path(base, id, now) {
        Ok(path) => Some(path),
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use time::{Date, Month, OffsetDateTime};
    use tracing::Subscriber;
    use tracing_subscriber::registry::LookupSpan;

    fn temp_log_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("client-logging-{name}-{}.log", std::process::id()))
    }

    fn file_layer<S>(writer: NonBlocking) -> impl Layer<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        fmt::layer().with_ansi(false).with_writer(writer)
    }

    #[test]
    fn game_path_formats_local_date_and_time_and_creates_directory() {
        let base = std::env::temp_dir().join(format!("client-logging-date-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let now = Date::from_calendar_date(2026, Month::January, 2)
            .unwrap()
            .with_hms(3, 4, 5)
            .unwrap()
            .assume_offset(time::UtcOffset::from_hms(9, 0, 0).unwrap());
        let path = game_path(&base.join("nested"), "game", now).unwrap();
        assert_eq!(path, base.join("nested/20260102/030405_game"));
        assert!(path.parent().unwrap().is_dir());
        assert_eq!(game_path(&base.join("nested"), "game", now).unwrap(), path);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn local_game_path_uses_current_local_time_and_handles_creation_failure() {
        let base =
            std::env::temp_dir().join(format!("client-logging-local-date-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let before = OffsetDateTime::now_local().unwrap();
        let path = local_game_path(&base, "game").unwrap();
        let after = OffsetDateTime::now_local().unwrap();
        assert!(
            path == game_path(&base, "game", before).unwrap()
                || path == game_path(&base, "game", after).unwrap()
        );
        let blocked = base.join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        assert!(local_game_path(&blocked, "game").is_none());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_writes_disable_only_that_writer() {
        struct BrokenWriter(Arc<AtomicUsize>);
        impl Write for BrokenWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(io::Error::other("disk error"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut failed = FailClosed::new(
            BrokenWriter(Arc::clone(&attempts)),
            Path::new("failed"),
            "test",
        );
        let mut output = Vec::new();
        let mut healthy = FailClosed::new(&mut output, Path::new("healthy"), "test");
        failed.write_all(b"first").unwrap();
        failed.write_all(b"second").unwrap();
        healthy.write_all(b"continues").unwrap();
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        drop(healthy);
        assert_eq!(output, b"continues");
    }

    #[test]
    fn no_file_without_rust_log_uses_info_console_only() {
        assert_eq!(
            resolve_filter_policy(None, false),
            FilterPolicy {
                console: DEFAULT_CONSOLE_FILTER.to_string(),
                file: None,
            }
        );
    }

    #[test]
    fn file_without_rust_log_uses_the_investigation_preset_only_for_file() {
        assert_eq!(
            resolve_filter_policy(None, true),
            FilterPolicy {
                console: DEFAULT_CONSOLE_FILTER.to_string(),
                file: Some(INVESTIGATION_FILE_FILTER.to_string()),
            }
        );
    }

    #[test]
    fn rust_log_without_file_overrides_the_console_filter() {
        let directives = "bot_core::push_pull=trace";
        assert_eq!(
            resolve_filter_policy(Some(directives), false),
            FilterPolicy {
                console: directives.to_string(),
                file: None,
            }
        );
    }

    #[test]
    fn rust_log_with_file_overrides_both_filters_without_adding_the_preset() {
        let directives = "bot_core::push_pull=trace";
        assert_eq!(
            resolve_filter_policy(Some(directives), true),
            FilterPolicy {
                console: directives.to_string(),
                file: Some(directives.to_string()),
            }
        );
    }

    #[test]
    fn per_layer_filters_keep_console_quiet_and_record_investigation_targets() {
        let console_path = temp_log_path("investigation-console-filter");
        let file_path = temp_log_path("investigation-file-filter");
        let _ = std::fs::remove_file(&console_path);
        let _ = std::fs::remove_file(&file_path);

        let (console_writer, console_guard) =
            tracing_appender::non_blocking(open_log_file(&console_path).unwrap());
        let (file_writer, file_guard) =
            tracing_appender::non_blocking(open_log_file(&file_path).unwrap());
        let subscriber = tracing_subscriber::registry()
            .with(file_layer(console_writer).with_filter(env_filter(DEFAULT_CONSOLE_FILTER)))
            .with(file_layer(file_writer).with_filter(env_filter(INVESTIGATION_FILE_FILTER)));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "unrelated", "unrelated info included");
            tracing::debug!(target: "bot_core::agent_decision", "agent debug included");
            tracing::debug!(target: "bot_core::push_pull", "push pull debug included");
            tracing::trace!(target: "bot_core::discard_selection", "discard trace included");
            tracing::trace!(target: "bot_core::defense", "defense trace included");
            tracing::debug!(target: "unrelated", "unrelated debug excluded");
            tracing::trace!(target: "unrelated", "unrelated trace excluded");
        });
        drop(console_guard);
        drop(file_guard);

        let console_contents = std::fs::read_to_string(&console_path).unwrap();
        let file_contents = std::fs::read_to_string(&file_path).unwrap();
        let _ = std::fs::remove_file(&console_path);
        let _ = std::fs::remove_file(&file_path);

        assert!(
            console_contents.contains("unrelated info included"),
            "{console_contents}"
        );
        for excluded in [
            "agent debug included",
            "push pull debug included",
            "discard trace included",
            "defense trace included",
            "unrelated debug excluded",
            "unrelated trace excluded",
        ] {
            assert!(
                !console_contents.contains(excluded),
                "{excluded}: {console_contents}"
            );
        }

        for included in [
            "unrelated info included",
            "agent debug included",
            "push pull debug included",
            "discard trace included",
            "defense trace included",
        ] {
            assert!(
                file_contents.contains(included),
                "{included}: {file_contents}"
            );
        }
        for excluded in ["unrelated debug excluded", "unrelated trace excluded"] {
            assert!(
                !file_contents.contains(excluded),
                "{excluded}: {file_contents}"
            );
        }
    }

    #[test]
    fn file_layer_writes_events_without_ansi_escape_sequence() {
        let path = temp_log_path("no-ansi");
        let _ = std::fs::remove_file(&path);

        let (writer, guard) = tracing_appender::non_blocking(open_log_file(&path).unwrap());
        let subscriber = tracing_subscriber::registry().with(file_layer(writer));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(request_id = 1, "action sent");
        });
        drop(guard);

        let contents = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert!(contents.contains("action sent"), "{contents}");
        assert!(contents.contains("request_id=1"), "{contents}");
        assert!(!contents.contains('\u{1b}'), "{contents:?}");
    }

    #[test]
    fn open_log_file_fails_for_missing_directory() {
        let path = temp_log_path("missing-dir").join("nested.log");
        let error = open_log_file(&path).unwrap_err();
        let LoggingError::OpenLogFile {
            path: reported_path,
            ..
        } = error;
        assert_eq!(reported_path, path);
    }
}
