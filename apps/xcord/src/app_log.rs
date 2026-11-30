//! Rotating application log writer.
//!
//! Files are named `YYYY-MM-DD_N.log`. A new file starts when the local date
//! changes or when the current file would exceed 5 MB. Files older than the
//! configured retention window are removed at startup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate};

const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub struct RotatingLog {
    dir: PathBuf,
    retention_days: i64,
    date: String,
    index: u32,
    file: File,
    size: u64,
}

impl RotatingLog {
    pub fn open(dir: &Path, retention_days: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let retention_days = retention_days.max(1) as i64;
        cleanup(dir, retention_days);
        let date = today();
        let mut index = 0u32;
        loop {
            let path = path_for(dir, &date, index);
            if !path.exists() {
                break;
            }
            let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            if size < MAX_BYTES {
                let file = OpenOptions::new().create(true).append(true).open(&path)?;
                return Ok(Self {
                    dir: dir.to_path_buf(),
                    retention_days,
                    date,
                    index,
                    file,
                    size,
                });
            }
            index += 1;
        }
        let path = path_for(dir, &date, index);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            retention_days,
            date,
            index,
            file,
            size: 0,
        })
    }

    fn next_file(&mut self) -> io::Result<()> {
        self.index += 1;
        let path = path_for(&self.dir, &self.date, self.index);
        self.file = OpenOptions::new().create(true).append(true).open(path)?;
        self.size = 0;
        Ok(())
    }
}

impl Write for RotatingLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let today = today();
        if today != self.date {
            self.date = today;
            self.index = 0;
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path_for(&self.dir, &self.date, 0))?;
            self.size = 0;
            cleanup(&self.dir, self.retention_days);
        }
        if self.size > 0 && self.size + buf.len() as u64 > MAX_BYTES {
            self.next_file()?;
        }
        self.file.write_all(buf)?;
        self.size += buf.len() as u64;
        self.file.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

fn path_for(dir: &Path, date: &str, index: u32) -> PathBuf {
    dir.join(format!("{date}_{index}.log"))
}

fn cleanup(dir: &Path, retention_days: i64) {
    let cutoff = Local::now().date_naive() - chrono::Duration::days(retention_days - 1);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((date, _)) = name.split_once('_') else {
            continue;
        };
        let Ok(date) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
            continue;
        };
        if date < cutoff {
            let _ = fs::remove_file(entry.path());
        }
    }
}
