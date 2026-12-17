//! Streaming Base64 receive worker.
//!
//! Raw PTY output is sent from the UI thread through a channel to a dedicated
//! thread.  This thread strips terminal control sequences, decodes complete
//! Base64 quartets, writes decoded bytes to a random temporary file and only
//! renames it after the shell prompt signals completion.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::Sender;
use base64::Engine as _;

pub(crate) enum Base64WorkerEvent {
    Progress {
        raw: u64,
        decoded: u64,
    },
    Finished {
        result: Result<PathBuf, String>,
        prompt: Option<String>,
        prompt_raw: Option<Vec<u8>>,
    },
}

pub(crate) fn spawn_worker(
    rx: Receiver<Vec<u8>>,
    cancel: Arc<AtomicBool>,
    events: Sender<Base64WorkerEvent>,
    directory: PathBuf,
    preferred_name: Option<String>,
    expected_prompt: Option<String>,
) -> Result<JoinHandle<()>, String> {
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = directory.join(format!(
        ".xcord-b64-{}-{}-{}.part",
        std::process::id(),
        stamp,
        std::thread::current().name().unwrap_or("worker")
    ));
    let file = File::create(&temporary).map_err(|error| error.to_string())?;
    thread::Builder::new()
        .name("xcord-base64-receive".into())
        .spawn(move || {
            run(
                rx,
                cancel,
                events,
                directory,
                temporary,
                file,
                preferred_name,
                expected_prompt,
            )
        })
        .map_err(|error| error.to_string())
}

fn run(
    rx: Receiver<Vec<u8>>,
    cancel: Arc<AtomicBool>,
    events: Sender<Base64WorkerEvent>,
    directory: PathBuf,
    temporary: PathBuf,
    file: File,
    preferred_name: Option<String>,
    expected_prompt: Option<String>,
) {
    let mut parser = Parser::new(expected_prompt);
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let mut last_progress = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            cleanup_temporary(&temporary);
            let _ = events.try_send(Base64WorkerEvent::Finished {
                result: Err("cancelled".into()),
                prompt: parser.prompt.clone(),
                prompt_raw: parser.prompt_raw.clone(),
            });
            return;
        }
        let received = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(data) => data,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if parser.idle >= Duration::from_secs(30 * 60) {
                    cleanup_temporary(&temporary);
                    let _ = events.try_send(Base64WorkerEvent::Finished {
                        result: Err("Base64 receive timed out.".into()),
                        prompt: parser.prompt.clone(),
                        prompt_raw: parser.prompt_raw.clone(),
                    });
                    return;
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if parser.prompt.is_none() {
                    cleanup_temporary(&temporary);
                    let _ = events.try_send(Base64WorkerEvent::Finished {
                        result: Err("Base64 stream ended before shell prompt.".into()),
                        prompt: parser.prompt.clone(),
                        prompt_raw: parser.prompt_raw.clone(),
                    });
                    return;
                }
                Vec::new()
            }
        };
        if !received.is_empty() {
            match parser.feed(&received, &mut writer) {
                Ok(()) => {}
                Err(error) => {
                    let _ = writer.flush();
                    cleanup_temporary(&temporary);
                    let _ = events.try_send(Base64WorkerEvent::Finished {
                        result: Err(error),
                        prompt: parser.prompt.clone(),
                        prompt_raw: parser.prompt_raw.clone(),
                    });
                    return;
                }
            }
        }
        if parser.prompt.is_some() {
            match parser.finish(
                &mut writer,
                &directory,
                preferred_name.as_deref(),
                &temporary,
            ) {
                Ok(path) => {
                    let _ = events.try_send(Base64WorkerEvent::Finished {
                        result: Ok(path),
                        prompt: parser.prompt.clone(),
                        prompt_raw: parser.prompt_raw.clone(),
                    });
                }
                Err(error) => {
                    let _ = writer.flush();
                    cleanup_temporary(&temporary);
                    let _ = events.try_send(Base64WorkerEvent::Finished {
                        result: Err(error),
                        prompt: parser.prompt.clone(),
                        prompt_raw: parser.prompt_raw.clone(),
                    });
                }
            }
            return;
        }
        if last_progress.elapsed() >= Duration::from_millis(200) {
            let _ = events.try_send(Base64WorkerEvent::Progress {
                raw: parser.raw_bytes,
                decoded: parser.decoded_bytes,
            });
            last_progress = Instant::now();
        }
    }
}

fn cleanup_temporary(path: &Path) {
    let _ = fs::remove_file(path);
}

struct Parser {
    line: Vec<u8>,
    pending: Vec<u8>,
    ended: bool,
    saw_data: bool,
    header_name: Option<String>,
    prompt: Option<String>,
    prompt_raw: Option<Vec<u8>>,
    expected_prompt: Option<String>,
    raw_bytes: u64,
    decoded_bytes: u64,
    idle: Duration,
}

impl Parser {
    fn new(expected_prompt: Option<String>) -> Self {
        Self {
            line: Vec::new(),
            pending: Vec::new(),
            ended: false,
            saw_data: false,
            header_name: None,
            prompt: None,
            prompt_raw: None,
            expected_prompt: expected_prompt.map(|s| s.trim_end().to_string()),
            raw_bytes: 0,
            decoded_bytes: 0,
            idle: Duration::ZERO,
        }
    }

    fn feed(&mut self, data: &[u8], writer: &mut BufWriter<File>) -> Result<(), String> {
        self.raw_bytes += data.len() as u64;
        self.idle = Duration::ZERO;
        for &byte in data {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.process_line(&line, writer)?;
                if self.prompt.is_some() {
                    return Ok(());
                }
            } else {
                self.line.push(byte);
                // `base64 -w 0` emits one enormous line. Process long
                // all-Base64 runs incrementally instead of buffering it all.
                if self.line.len() >= 4096 {
                    let text = String::from_utf8_lossy(&self.line).trim().to_string();
                    if is_base64_line(&text) {
                        self.line.clear();
                        self.saw_data = true;
                        self.feed_base64(text.as_bytes(), writer)?;
                    }
                }
            }
        }
        if !self.line.is_empty()
            && looks_like_prompt_bytes(&self.line, self.expected_prompt.as_deref())
        {
            let text = cleaned_line(&self.line);
            if is_prompt(&text, self.expected_prompt.as_deref()) {
                self.prompt = Some(text);
                self.prompt_raw = Some(self.line.clone());
            }
        }
        Ok(())
    }

    fn process_line(&mut self, line: &[u8], writer: &mut BufWriter<File>) -> Result<(), String> {
        let text = cleaned_line(line);
        if text.is_empty() {
            return Ok(());
        }
        if let Some(name) = text
            .strip_prefix("filename:")
            .or_else(|| text.strip_prefix("file:"))
        {
            if !self.saw_data && !name.trim().is_empty() {
                self.header_name = Some(name.trim().to_string());
            }
            return Ok(());
        }
        if is_prompt(&text, self.expected_prompt.as_deref()) {
            self.prompt = Some(text);
            self.prompt_raw = Some(line.to_vec());
            return Ok(());
        }
        if is_base64_line(&text) {
            self.saw_data = true;
            self.feed_base64(text.trim().as_bytes(), writer)?;
        }
        Ok(())
    }

    fn feed_base64(&mut self, bytes: &[u8], writer: &mut BufWriter<File>) -> Result<(), String> {
        for &byte in bytes {
            if byte.is_ascii_whitespace() {
                continue;
            }
            if self.ended {
                return Err("Base64 data continues after final padding.".into());
            }
            self.pending.push(byte);
            if self.pending.len() == 4 {
                if self.pending.contains(&b'=') {
                    self.ended = true;
                }
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(&self.pending)
                    .map_err(|error| format!("invalid Base64 data: {error}"))?;
                writer
                    .write_all(&decoded)
                    .map_err(|error| error.to_string())?;
                self.decoded_bytes += decoded.len() as u64;
                self.pending.clear();
            }
        }
        Ok(())
    }

    fn finish(
        &mut self,
        writer: &mut BufWriter<File>,
        directory: &Path,
        preferred_name: Option<&str>,
        temporary: &Path,
    ) -> Result<PathBuf, String> {
        if !self.pending.is_empty() {
            return Err("Base64 stream is incomplete.".into());
        }
        if !self.saw_data {
            return Err("No Base64 data found in the command output.".into());
        }
        writer.flush().map_err(|error| error.to_string())?;
        let fallback = self
            .header_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| format!("base64-{}.bin", unix_seconds()));
        let name = preferred_name
            .filter(|name| !name.trim().is_empty())
            .map(str::to_string)
            .unwrap_or(fallback);
        let name = sanitize_filename(&name);
        let final_path = unique_file_path(directory, &name);
        fs::rename(temporary, &final_path).map_err(|error| error.to_string())?;
        Ok(final_path)
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn cleaned_line(line: &[u8]) -> String {
    let raw = String::from_utf8_lossy(line);
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    for next in chars.by_ref() {
                        if next == '\u{7}' {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {}
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out.trim().to_string()
}

fn looks_like_prompt_bytes(line: &[u8], expected: Option<&str>) -> bool {
    is_prompt(&cleaned_line(line), expected)
}

fn is_prompt(text: &str, expected: Option<&str>) -> bool {
    let text = text.trim_end();
    if text.is_empty() {
        return false;
    }
    if expected.is_some_and(|prompt| text == prompt) {
        return true;
    }
    let marker = text
        .chars()
        .next_back()
        .is_some_and(|ch| matches!(ch, '$' | '#' | '%' | '>' | '❯' | 'λ'));
    marker && !text.chars().any(char::is_whitespace)
}

fn is_base64_line(text: &str) -> bool {
    let text = text.trim();
    if text.len() < 4 {
        return false;
    }
    let bytes = text.as_bytes();
    let mut padding = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'=' {
            if index < bytes.len().saturating_sub(2) {
                return false;
            }
            padding += 1;
            if padding > 2 {
                return false;
            }
        } else if padding > 0 {
            return false;
        } else if !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/')) {
            return false;
        }
    }
    true
}

fn sanitize_filename(name: &str) -> String {
    let name = name.trim().trim_matches(|ch| ch == '"' || ch == '\'');
    let base = Path::new(name)
        .file_name()
        .and_then(|part| part.to_str())
        .unwrap_or(name);
    let mut result = String::new();
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            result.push('_');
        } else {
            result.push(ch);
        }
    }
    let result = result.trim().trim_end_matches(['.', ' ']).to_string();
    if result.is_empty() || result == "." || result == ".." {
        format!("base64-{}.bin", unix_seconds())
    } else {
        result
    }
}

fn unique_file_path(dir: &Path, name: &str) -> PathBuf {
    let mut path = dir.join(name);
    if !path.exists() {
        return path;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file");
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    let mut index = 1;
    loop {
        let candidate = if extension.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{extension}")
        };
        path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn streams_wrapped_base64_and_renames_after_prompt() {
        let dir = std::env::temp_dir().join(format!(
            "xcord-stream-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let temporary = dir.join("random.part");
        let file = File::create(&temporary).unwrap();
        let mut writer = BufWriter::new(file);
        let mut parser = Parser::new(Some("xubao@host:~$".into()));
        let payload = b"hello streaming base64\n";
        let encoded = STANDARD.encode(payload);
        let mut stream = Vec::new();
        stream.extend_from_slice(b"xubao@host:~$ base64 abc.txt\r\n");
        for chunk in encoded.as_bytes().chunks(8) {
            stream.extend_from_slice(chunk);
            stream.extend_from_slice(b"\r\n");
        }
        // Feed in deliberately awkward chunks to exercise line assembly.
        for chunk in stream.chunks(17) {
            parser.feed(chunk, &mut writer).unwrap();
        }
        parser.feed(b"xubao@host:~$", &mut writer).unwrap();
        assert!(parser.prompt.is_some());
        let final_path = parser
            .finish(&mut writer, &dir, Some("abc.txt"), &temporary)
            .unwrap();
        assert_eq!(final_path.file_name().unwrap(), "abc.txt");
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        assert!(!temporary.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_filename_uses_basename() {
        assert_eq!(sanitize_filename("/tmp/xx/cc/a.txt"), "a.txt");
        assert_eq!(sanitize_filename("C:\\tmp\\xx\\a.txt"), "a.txt");
    }

    #[test]
    fn rejects_incomplete_tail() {
        let mut parser = Parser::new(None);
        assert!(
            parser
                .feed_base64(b"QUJDRA", &mut BufWriter::new(tempfile()))
                .is_err()
                || !parser.pending.is_empty()
        );
    }

    fn tempfile() -> File {
        let dir = std::env::temp_dir();
        File::open(dir.join("xcord-nonexistent-stream-test")).unwrap_or_else(|_| {
            let p = dir.join(format!("xcord-stream-dummy-{}.tmp", std::process::id()));
            File::create(p).unwrap()
        })
    }
}
