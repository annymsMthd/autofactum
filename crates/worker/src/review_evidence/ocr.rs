use std::{
    fs::File,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{ScanFailure, VisibleTextReader};

pub(super) const MAX_TEXT_BYTES: usize = 256 * 1024;

/// A trusted, locally installed Tesseract executable and its trained data.
/// The process receives no inherited environment or caller-provided arguments.
pub struct Tesseract {
    executable: PathBuf,
    trained_data: PathBuf,
}

impl Tesseract {
    pub fn new(executable: PathBuf, trained_data: PathBuf) -> Result<Self, ScanFailure> {
        if !executable.is_absolute() || !trained_data.is_absolute() {
            return Err(ScanFailure::Unavailable);
        }
        Ok(Self {
            executable,
            trained_data,
        })
    }
}

impl VisibleTextReader for Tesseract {
    fn read_text(&self, ppm: File) -> Result<Vec<u8>, ScanFailure> {
        self.read_text_with_timeout(ppm, Duration::from_secs(15))
    }
}

impl Tesseract {
    fn read_text_with_timeout(&self, ppm: File, timeout: Duration) -> Result<Vec<u8>, ScanFailure> {
        let mut child = Command::new(&self.executable)
            .env_clear()
            .env("LC_ALL", "C")
            .env("OMP_THREAD_LIMIT", "1")
            .args(["stdin", "stdout", "--tessdata-dir"])
            .arg(&self.trained_data)
            .args(["-l", "eng", "--dpi", "96", "--psm", "11"])
            .stdin(Stdio::from(ppm))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| ScanFailure::Unavailable)?;

        // Drain concurrently, without retaining unbounded output. Close the
        // pipe on overflow. Tesseract is a single process; kill and reap it
        // before returning on timeout or wait failure.
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        thread::scope(|scope| {
            let text = scope.spawn(move || read_bounded(stdout, MAX_TEXT_BYTES));
            let diagnostics = scope.spawn(move || read_bounded(stderr, 0));
            let deadline = Instant::now() + timeout;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(ScanFailure::Unavailable);
                    }
                }
            };
            let text = text.join().map_err(|_| ScanFailure::Unavailable)??;
            diagnostics.join().map_err(|_| ScanFailure::Unavailable)??;
            if !status?.success() {
                return Err(ScanFailure::Unavailable);
            }
            Ok(text)
        })
    }
}

fn read_bounded(reader: impl Read, max: usize) -> Result<Vec<u8>, ScanFailure> {
    let mut bytes = Vec::new();
    reader
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ScanFailure::Unavailable)?;
    if bytes.len() > max {
        return Err(ScanFailure::Unavailable);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Seek, Write},
        os::unix::fs::PermissionsExt,
    };

    #[test]
    fn adapter_requires_a_clean_bounded_local_process_result() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("fake-ocr");
        let ocr = Tesseract::new(executable.clone(), temp.path().into()).unwrap();
        let run = |body: &str| {
            fs::write(&executable, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            let mut ppm = tempfile::tempfile().unwrap();
            ppm.write_all(b"P6\n1 1\n255\n\0\0\0").unwrap();
            ppm.rewind().unwrap();
            ocr.read_text_with_timeout(ppm, Duration::from_millis(250))
        };
        assert_eq!(
            run("read -r header; [ \"$header\" = P6 ] || exit 2; printf 'recognized text'"),
            Ok(b"recognized text".to_vec())
        );
        for failure in [
            "exit 3",
            "printf warning >&2; printf partial",
            "while :; do :; done",
        ] {
            assert_eq!(run(failure), Err(ScanFailure::Unavailable));
        }
    }
}
