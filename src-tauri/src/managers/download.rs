//! Downloading a model's files: one job per model at a time, a cancel that
//! takes effect while the connection waits, and a connection that stops
//! sending data ends the job with an error instead of hanging.

use anyhow::Result;
use futures_util::StreamExt;
use log::{info, warn};
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::model::{existing_component_ok, verify_sha256, ModelComponent};

/// How often a waiting download looks at its cancel flag.
const TICK: Duration = Duration::from_millis(100);

/// A connection that sends nothing for this long ends the download.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a new download of a model waits for its cancelled job to exit.
pub(crate) const CANCELLED_JOB_WAIT: Duration = Duration::from_secs(10);

/// How often progress is reported while bytes arrive.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// The download jobs running, one per model. A job holds its model until
/// its worker exits, cancelled or not, so a new download never writes the
/// files of one still running.
#[derive(Default)]
pub(crate) struct DownloadJobs {
    jobs: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

pub(crate) enum Claim {
    /// This caller runs the download; the model is released when the guard
    /// drops.
    Claimed(JobGuard),
    /// A download of the model is already running.
    Running,
}

impl DownloadJobs {
    /// Claims `model_id`. A job that is running and not cancelled is left
    /// alone ([`Claim::Running`]); a cancelled one is waited for, up to
    /// `wait`, so the new job starts once the old worker has exited.
    pub async fn claim(self: &Arc<Self>, model_id: &str, wait: Duration) -> Result<Claim> {
        let started = Instant::now();
        loop {
            {
                let mut jobs = self.jobs.lock().unwrap();
                match jobs.get(model_id) {
                    None => {
                        let flag = Arc::new(AtomicBool::new(false));
                        jobs.insert(model_id.to_string(), Arc::clone(&flag));
                        return Ok(Claim::Claimed(JobGuard {
                            jobs: Arc::clone(self),
                            model_id: model_id.to_string(),
                            flag,
                        }));
                    }
                    Some(flag) if !flag.load(Ordering::SeqCst) => return Ok(Claim::Running),
                    Some(_) => {}
                }
            }
            if started.elapsed() >= wait {
                anyhow::bail!("The cancelled download of {model_id} is still stopping");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Holds `model_id` for work that is not a download (a delete), or
    /// `None` when a job holds it. The model does not count as downloading
    /// meanwhile, and a download waits for the guard to drop.
    pub fn reserve(self: &Arc<Self>, model_id: &str) -> Option<JobGuard> {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.contains_key(model_id) {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(true));
        jobs.insert(model_id.to_string(), Arc::clone(&flag));
        Some(JobGuard {
            jobs: Arc::clone(self),
            model_id: model_id.to_string(),
            flag,
        })
    }

    /// Asks the job of `model_id` to stop. Returns whether one was running.
    pub fn cancel(&self, model_id: &str) -> bool {
        let jobs = self.jobs.lock().unwrap();
        match jobs.get(model_id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Whether a job of `model_id` exists, cancelled or not: its worker may
    /// still be writing.
    pub fn holds(&self, model_id: &str) -> bool {
        self.jobs.lock().unwrap().contains_key(model_id)
    }

    /// Whether a job of `model_id` is running and was not cancelled.
    pub fn is_running(&self, model_id: &str) -> bool {
        self.jobs
            .lock()
            .unwrap()
            .get(model_id)
            .is_some_and(|flag| !flag.load(Ordering::SeqCst))
    }
}

/// Holds a model's download job; dropping it releases the model.
pub(crate) struct JobGuard {
    jobs: Arc<DownloadJobs>,
    model_id: String,
    flag: Arc<AtomicBool>,
}

impl JobGuard {
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.flag
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        let mut jobs = self.jobs.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs
            .get(&self.model_id)
            .is_some_and(|flag| Arc::ptr_eq(flag, &self.flag))
        {
            jobs.remove(&self.model_id);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Every file is in place; the bytes they hold.
    Completed(u64),
    Cancelled,
}

/// `future`'s output, or `None` once `cancel` is set. Fails when `future`
/// has not finished `stall` after the call.
async fn unless_cancelled<F: Future>(
    future: F,
    cancel: &AtomicBool,
    stall: Duration,
    waiting_for: &str,
) -> Result<Option<F::Output>> {
    let mut future = std::pin::pin!(future);
    let deadline = Instant::now() + stall;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if let Ok(output) = tokio::time::timeout(TICK, &mut future).await {
            return Ok(Some(output));
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "The connection stopped: no {waiting_for} for {} s",
                stall.as_secs()
            );
        }
    }
}

/// Downloads each of `components` into `dir`, resuming a `.partial` file
/// left by an earlier attempt and keeping a file already there when it
/// matches its SHA-256. `progress` gets the bytes so far and the expected
/// total. A partial file stays for the next attempt when the connection
/// fails or the job is cancelled, and goes when it is the wrong size or
/// the wrong file.
pub(crate) async fn download_components(
    client: &reqwest::Client,
    dir: &Path,
    components: &[ModelComponent],
    cancel: &AtomicBool,
    stall: Duration,
    mut progress: impl FnMut(u64, u64),
) -> Result<Outcome> {
    fs::create_dir_all(dir)?;
    let total_estimate: u64 = components.iter().map(|c| c.size_mb * 1024 * 1024).sum();
    // Bytes of the components already in place.
    let mut prior: u64 = 0;

    for component in components {
        let final_path = dir.join(&component.filename);
        let partial_path = dir.join(format!("{}.partial", &component.filename));

        if existing_component_ok(&final_path, component.sha256.as_deref()) {
            prior += final_path
                .metadata()
                .map(|m| m.len())
                .unwrap_or(component.size_mb * 1024 * 1024);
            continue;
        }

        let mut resume: u64 = match partial_path.metadata() {
            Ok(meta) => {
                info!("Resuming {} from byte {}", component.filename, meta.len());
                meta.len()
            }
            Err(_) => {
                info!("Downloading {} from {}", component.filename, component.url);
                0
            }
        };

        let send = |from: u64| {
            let mut request = client.get(&component.url);
            if from > 0 {
                request = request.header("Range", format!("bytes={from}-"));
            }
            request.send()
        };
        let Some(response) = unless_cancelled(send(resume), cancel, stall, "response").await?
        else {
            return Ok(Outcome::Cancelled);
        };
        let mut response = response?;

        // A partial file left whole (the app quit before renaming it) gets
        // 416 for a range from its end: it is checked and kept, or
        // discarded and fetched again from the start.
        if resume > 0 && response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            drop(response);
            let whole = component
                .sha256
                .as_deref()
                .is_some_and(|sha| verify_sha256(&partial_path, sha).is_ok());
            if whole {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(Outcome::Cancelled);
                }
                fs::rename(&partial_path, &final_path)?;
                prior += resume;
                info!(
                    "Kept the complete partial download of {}",
                    component.filename
                );
                continue;
            }
            let _ = fs::remove_file(&partial_path);
            resume = 0;
            let Some(fresh) = unless_cancelled(send(0), cancel, stall, "response").await? else {
                return Ok(Outcome::Cancelled);
            };
            response = fresh?;
        }

        // A server that ignores the range sends the whole file: start over.
        if resume > 0 && response.status() == reqwest::StatusCode::OK {
            warn!(
                "Server doesn't support range requests for {}, restarting",
                component.filename
            );
            drop(response);
            let _ = fs::remove_file(&partial_path);
            resume = 0;
            let Some(fresh) = unless_cancelled(send(0), cancel, stall, "response").await? else {
                return Ok(Outcome::Cancelled);
            };
            response = fresh?;
        }

        if !response.status().is_success() {
            anyhow::bail!(
                "Failed to download {}: HTTP {}",
                component.filename,
                response.status()
            );
        }

        let expected = resume
            + response
                .content_length()
                .unwrap_or(component.size_mb * 1024 * 1024);
        let mut written = resume;
        let mut stream = response.bytes_stream();
        let mut file = if resume > 0 {
            fs::OpenOptions::new().append(true).open(&partial_path)?
        } else {
            fs::File::create(&partial_path)?
        };

        progress(prior + written, total_estimate);
        let mut last_report = Instant::now();
        loop {
            let Some(next) = unless_cancelled(stream.next(), cancel, stall, "data").await? else {
                info!("Download of {} cancelled", component.filename);
                return Ok(Outcome::Cancelled);
            };
            let Some(chunk) = next else { break };
            let chunk = chunk?;
            file.write_all(&chunk)?;
            written += chunk.len() as u64;
            if last_report.elapsed() >= PROGRESS_EVERY {
                progress(prior + written, total_estimate);
                last_report = Instant::now();
            }
        }
        file.flush()?;
        drop(file);
        progress(prior + written, total_estimate);

        let actual = partial_path.metadata()?.len();
        if actual != expected {
            let _ = fs::remove_file(&partial_path);
            anyhow::bail!(
                "Download of {} incomplete: expected {expected} bytes, got {actual}",
                component.filename
            );
        }
        // A file that is not the one the model lists is discarded.
        if let Some(sha) = component.sha256.as_deref() {
            if let Err(e) = verify_sha256(&partial_path, sha) {
                let _ = fs::remove_file(&partial_path);
                return Err(e);
            }
        }
        // A cancel during the check leaves the verified file as a partial:
        // the next attempt keeps it without downloading it again.
        if cancel.load(Ordering::SeqCst) {
            return Ok(Outcome::Cancelled);
        }
        fs::rename(&partial_path, &final_path)?;
        prior += written;
        info!("Downloaded {}", component.filename);
    }

    progress(prior, prior);
    Ok(Outcome::Completed(prior))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sha256_hex(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reader-download-{name}-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A server that answers every request with `body` and then, when
    /// `hang` is set, keeps the connection open without sending the rest.
    async fn serve(body: Vec<u8>, declared_len: usize, hang: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.flush().await;
                    if hang {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                });
            }
        });
        format!("http://{addr}/file.bin")
    }

    fn component(url: String, data: &[u8]) -> ModelComponent {
        ModelComponent {
            url,
            filename: "file.bin".to_string(),
            size_mb: 1,
            sha256: Some(sha256_hex(data)),
        }
    }

    #[tokio::test]
    async fn downloads_and_checks_a_file() {
        let data = b"hello reader".to_vec();
        let url = serve(data.clone(), data.len(), false).await;
        let dir = temp_dir("ok");
        let outcome = download_components(
            &reqwest::Client::new(),
            &dir,
            &[component(url, &data)],
            &AtomicBool::new(false),
            Duration::from_secs(5),
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Completed(data.len() as u64));
        assert_eq!(fs::read(dir.join("file.bin")).unwrap(), data);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A connection that stops sending ends the download with an error and
    /// keeps what arrived for the next attempt.
    #[tokio::test]
    async fn a_stalled_connection_fails_and_keeps_the_partial_file() {
        let data = b"first half".to_vec();
        let url = serve(data.clone(), 1000, true).await;
        let dir = temp_dir("stall");
        let started = Instant::now();
        let error = download_components(
            &reqwest::Client::new(),
            &dir,
            &[component(url, &data)],
            &AtomicBool::new(false),
            Duration::from_millis(400),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(error.to_string().contains("connection stopped"), "{error}");
        assert_eq!(fs::read(dir.join("file.bin.partial")).unwrap(), data);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A cancel ends a download whose connection is waiting, without
    /// waiting for data.
    #[tokio::test]
    async fn a_cancel_stops_a_waiting_download() {
        let data = b"first half".to_vec();
        let url = serve(data.clone(), 1000, true).await;
        let dir = temp_dir("cancel");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let partial = dir.join("file.bin.partial");
        let first_chunk = data.len() as u64;
        // Cancels once the first bytes are on disk, while the server
        // withholds the rest of the body.
        tokio::spawn(async move {
            while partial.metadata().map(|m| m.len()).unwrap_or(0) < first_chunk {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let outcome = download_components(
            &reqwest::Client::new(),
            &dir,
            &[component(url, &data)],
            &cancel,
            Duration::from_secs(30),
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(fs::read(dir.join("file.bin.partial")).unwrap(), data);
        assert!(!dir.join("file.bin").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A cancel that comes once every byte arrived leaves the file as a
    /// partial, not installed.
    #[tokio::test]
    async fn a_cancel_after_the_last_byte_does_not_install() {
        let data = b"whole file".to_vec();
        let url = serve(data.clone(), data.len(), false).await;
        let dir = temp_dir("late-cancel");
        let cancel = AtomicBool::new(false);
        let outcome = download_components(
            &reqwest::Client::new(),
            &dir,
            &[component(url, &data)],
            &cancel,
            Duration::from_secs(5),
            |downloaded, _| {
                if downloaded == data.len() as u64 {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(fs::read(dir.join("file.bin.partial")).unwrap(), data);
        assert!(!dir.join("file.bin").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A cancelled job keeps its model until its worker exits: a new
    /// download waits for it instead of writing the same files.
    #[tokio::test]
    async fn a_new_job_waits_for_the_cancelled_one_to_exit() {
        let jobs = Arc::new(DownloadJobs::default());
        let Claim::Claimed(first) = jobs.claim("m", Duration::ZERO).await.unwrap() else {
            panic!("first claim refused");
        };
        assert!(matches!(
            jobs.claim("m", Duration::ZERO).await.unwrap(),
            Claim::Running
        ));
        assert!(jobs.cancel("m"));
        assert!(!jobs.is_running("m"));
        assert!(jobs.holds("m"));
        // Still held while the cancelled worker runs.
        assert!(jobs.claim("m", Duration::from_millis(100)).await.is_err());

        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(first);
        });
        let second = jobs.claim("m", Duration::from_secs(2)).await.unwrap();
        release.await.unwrap();
        assert!(matches!(second, Claim::Claimed(_)));
        assert!(jobs.is_running("m"));
        drop(second);
        assert!(!jobs.holds("m"));
    }

    /// A delete holds the model: no download starts meanwhile, and the
    /// model does not show as downloading.
    #[tokio::test]
    async fn a_reserved_model_is_not_downloading_and_waits_a_download() {
        let jobs = Arc::new(DownloadJobs::default());
        let deleting = jobs.reserve("m").unwrap();
        assert!(!jobs.is_running("m"));
        assert!(jobs.reserve("m").is_none());
        assert!(jobs.claim("m", Duration::from_millis(50)).await.is_err());
        drop(deleting);
        let download = jobs.claim("m", Duration::ZERO).await.unwrap();
        assert!(matches!(download, Claim::Claimed(_)));
        assert!(jobs.reserve("m").is_none());
    }
}
