//! Session-scoped loopback transport for authorized Bilibili media URLs.
//! Only API requests use account cookies. CDN URLs are never persisted or logged.
use anyhow::{Result, anyhow};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
pub use pordo_core::video_sources::bilibili::*;
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

pub struct Source {
    pub video: String,
    pub audio: Option<String>,
    pub analysis_audio: Option<AnalysisSource>,
    pub duration: f64,
    server: tokio::task::JoinHandle<()>,
    cancel: CancellationToken,
}
#[derive(Clone, PartialEq, Eq)]
pub struct AnalysisSource {
    pub url: String,
    pub bitrate: Option<u64>,
}
impl Drop for Source {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.server.abort();
    }
}
struct Proxy {
    api: Arc<Bilibili>,
    media: reqwest::Client,
    playback: RwLock<Playback>,
    refresh: Mutex<Instant>,
    token: String,
    cancel: CancellationToken,
}
pub async fn start(api: Arc<Bilibili>, playback: Playback) -> Result<Source> {
    let duration = playback.duration;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let base = format!("http://{address}/{token}");
    let video = format!("{base}/video.mp4");
    let audio = playback.audio.as_ref().map(|_| format!("{base}/audio.m4a"));
    let analysis_audio = playback
        .analysis_audio
        .as_ref()
        .map(|stream| AnalysisSource {
            url: format!("{base}/analysis.m4a"),
            bitrate: stream.bitrate,
        });
    let cancel = CancellationToken::new();
    let state = Arc::new(Proxy {
        api,
        media: Bilibili::media_client()?,
        playback: RwLock::new(playback),
        refresh: Mutex::new(Instant::now() - std::time::Duration::from_secs(60)),
        token,
        cancel: cancel.clone(),
    });
    let app = Router::new()
        .route("/{token}/{kind}", get(serve))
        .with_state(state);
    let shutdown = cancel.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await;
    });
    Ok(Source {
        video,
        audio,
        analysis_audio,
        duration,
        server,
        cancel,
    })
}
async fn serve(
    State(state): State<Arc<Proxy>>,
    Path((token, kind)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if token != state.token {
        return StatusCode::NOT_FOUND.into_response();
    }
    let kind = match kind.as_str() {
        "video.mp4" => StreamKind::Video,
        "audio.m4a" => StreamKind::Audio,
        "analysis.m4a" => StreamKind::Analysis,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    // Do not forward arbitrary caller headers to the service, especially cookies.
    let range = match headers.get("range") {
        Some(value) => match value.to_str() {
            Ok(value) if valid_range(value) => Some(value.to_owned()),
            _ => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
        },
        None => None,
    };
    tokio::select! {
        _ = state.cancel.cancelled() => StatusCode::GONE.into_response(),
        result = fetch(&state, kind, range.as_deref()) => match result {
            Ok(response) => response,
            Err(_) => StatusCode::BAD_GATEWAY.into_response(),
        }
    }
}
fn valid_range(value: &str) -> bool {
    let Some((start, end)) = value.strip_prefix("bytes=").and_then(|v| v.split_once('-')) else {
        return false;
    };
    (!start.is_empty() || !end.is_empty())
        && (start.is_empty() || start.parse::<u64>().is_ok())
        && (end.is_empty() || end.parse::<u64>().is_ok())
        && (start.is_empty()
            || end.is_empty()
            || start.parse::<u64>().unwrap() <= end.parse::<u64>().unwrap())
}
#[derive(Clone, Copy)]
enum StreamKind {
    Video,
    Audio,
    Analysis,
}

fn same_representation(left: Option<&Stream>, right: Option<&Stream>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            left.codec == right.codec
                && left.representation == right.representation
                && (left.representation.is_some() || left.bitrate == right.bitrate)
        }
        (None, None) => true,
        _ => false,
    }
}

async fn fetch(state: &Proxy, kind: StreamKind, range: Option<&str>) -> Result<Response> {
    for attempt in 0..2 {
        let playback = state.playback.read().await.clone();
        let stream = match kind {
            StreamKind::Video => Some(&playback.video),
            StreamKind::Audio => playback.audio.as_ref(),
            StreamKind::Analysis => playback.analysis_audio.as_ref(),
        }
        .ok_or_else(|| anyhow!("Missing audio"))?;
        for url in &stream.urls {
            let mut request = state
                .media
                .get(url.clone())
                .header("Referer", REFERER)
                .header("Accept-Encoding", "identity");
            if let Some(range) = range {
                request = request.header("Range", range);
            }
            let Ok(remote) = request.send().await else {
                continue;
            };
            let status = remote.status();
            if !status.is_success() {
                continue;
            }
            if range.is_some() && status != StatusCode::PARTIAL_CONTENT {
                continue;
            }
            let mut response = Response::builder().status(status);
            for name in [
                "content-type",
                "content-length",
                "content-range",
                "accept-ranges",
            ] {
                if let Some(value) = remote.headers().get(name) {
                    response = response.header(name, value);
                }
            }
            // Read ahead independently of decoder demand, bounded to 2 MiB for
            // video and 512 KiB for audio (plus one incoming network chunk).
            return Ok(response.body(buffered_body(
                remote.bytes_stream(),
                state.cancel.clone(),
                if matches!(kind, StreamKind::Video) {
                    32
                } else {
                    8
                },
            ))?);
        }
        if attempt == 0 {
            // Serialize renewals; a concurrent audio/video request can reuse the new URLs.
            let mut refreshed = state.refresh.lock().await;
            if refreshed.elapsed() >= std::time::Duration::from_secs(5) {
                let mut next = state
                    .api
                    .resolve(&playback.bvid, playback.cid, playback.quality)
                    .await?;
                anyhow::ensure!(
                    next.quality == playback.quality
                        && next.video.codec == playback.video.codec
                        && same_representation(next.audio.as_ref(), playback.audio.as_ref()),
                    "Playback representation changed"
                );
                // Refresh signed CDN URLs without changing what a byte range refers to.
                if !same_representation(
                    next.analysis_audio.as_ref(),
                    playback.analysis_audio.as_ref(),
                ) {
                    next.analysis_audio = playback.analysis_audio;
                }
                *state.playback.write().await = next;
                *refreshed = Instant::now();
            }
        }
    }
    Err(anyhow!("Video source unavailable"))
}

struct ReadAhead(tokio::task::JoinHandle<()>);
impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.0.abort();
    }
}
fn buffered_body<S, E>(stream: S, cancel: CancellationToken, slots: usize) -> Body
where
    S: futures_util::Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
    E: Send + 'static,
{
    use futures_util::StreamExt;
    let (tx, rx) = tokio::sync::mpsc::channel(slots);
    let body_cancel = cancel.clone();
    let producer = tokio::spawn(async move {
        let mut stream = std::pin::pin!(stream);
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tx.closed() => return,
                chunk = stream.next() => chunk,
            };
            let mut bytes = match chunk {
                Some(Ok(bytes)) => bytes,
                Some(Err(_)) => {
                    let _ = tx
                        .send(Err(std::io::Error::other("Video stream interrupted")))
                        .await;
                    return;
                }
                None => return,
            };
            while !bytes.is_empty() {
                let chunk = bytes.split_to(bytes.len().min(64 * 1024));
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    result = tx.send(Ok(chunk)) => if result.is_err() { return; },
                }
            }
        }
    });
    let body = futures_util::stream::unfold(
        (rx, ReadAhead(producer), body_cancel),
        |(mut rx, producer, cancel)| async move {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                bytes = rx.recv() => bytes.map(|bytes| (bytes, (rx, producer, cancel))),
            }
        },
    );
    Body::from_stream(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn read_ahead_is_bounded_and_stops_when_the_consumer_or_source_leaves() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let stream = futures_util::stream::poll_fn(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Ready(Some(Ok::<_, ()>(Bytes::from(vec![0; 64 * 1024]))))
        });
        let body = buffered_body(stream, CancellationToken::new(), 2);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            reads.load(Ordering::SeqCst),
            3,
            "two queued blocks and one in flight"
        );
        drop(body);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        let cancel = CancellationToken::new();
        let body = buffered_body(
            futures_util::stream::pending::<Result<Bytes, ()>>(),
            cancel.clone(),
            2,
        );
        cancel.cancel();
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            axum::body::to_bytes(body, 100),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(bytes.is_empty());
    }
    #[test]
    fn range_input_rejects_multiple_and_invalid_ranges() {
        for value in ["bytes=0-511", "bytes=512-", "bytes=-512"] {
            assert!(valid_range(value));
        }
        for value in [
            "bytes=-",
            "bytes=3-1",
            "bytes=0-1,5-6",
            "bytes=x-9",
            "bytes=0-1\r\nCookie: secret",
        ] {
            assert!(!valid_range(value));
        }
    }
    #[tokio::test]
    async fn loopback_preserves_range_uses_backups_and_never_forwards_credentials() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/media",
                get(|headers: HeaderMap| async move {
                    assert!(headers.get("cookie").is_none());
                    assert_eq!(headers["referer"], REFERER);
                    assert_eq!(headers["range"], "bytes=2-3");
                    Response::builder()
                        .status(206)
                        .header("Content-Range", "bytes 2-3/8")
                        .header("Content-Length", "2")
                        .body(Body::from("cd"))
                        .unwrap()
                }),
            )
            .route(
                "/unavailable",
                get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
            )
            .route("/audio-high", get(|| async { "high" }))
            .route("/audio-low", get(|| async { "low" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let stream = Stream {
            urls: vec![
                format!("http://{address}/unavailable").parse().unwrap(),
                format!("http://{address}/media").parse().unwrap(),
            ],
            codec: "avc1".into(),
            representation: Some(16),
            bitrate: None,
        };
        let audio_track = |suffix, representation, bitrate| Stream {
            urls: vec![format!("http://{address}/{suffix}").parse().unwrap()],
            codec: "mp4a.40.2".into(),
            representation: Some(representation),
            bitrate: Some(bitrate),
        };
        let source = start(
            Arc::new(Bilibili::new(None).unwrap()),
            Playback {
                bvid: "BV1xx411c7mD".into(),
                cid: 1,
                quality: 16,
                duration: 8.0,
                qualities: vec![],
                video: stream,
                audio: Some(audio_track("audio-high", 30280, 160_000)),
                analysis_audio: Some(audio_track("audio-low", 30216, 65_000)),
            },
        )
        .await
        .unwrap();
        let client = reqwest::Client::new();
        let analysis = source.analysis_audio.as_ref().unwrap();
        assert_eq!(analysis.bitrate, Some(65_000));
        for (url, expected) in [
            (source.audio.as_ref().unwrap(), "high"),
            (&analysis.url, "low"),
        ] {
            let response = client
                .get(url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            assert_eq!(response.text().await.unwrap(), expected);
        }
        let response = client
            .get(&source.video)
            .header("Range", "bytes=2-3")
            .header("Cookie", "SESSDATA=must-not-leak")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 2-3/8");
        assert_eq!(response.text().await.unwrap(), "cd");
        let response = client
            .get(&source.video)
            .header("Range", "bytes=0-1,3-4")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 416);
        let wrong = source
            .video
            .rsplit_once('/')
            .unwrap()
            .0
            .rsplit_once('/')
            .unwrap()
            .0
            .to_string()
            + "/wrong/video.mp4";
        assert_eq!(client.get(wrong).send().await.unwrap().status(), 404);
        drop(source);
        server.abort();
    }
}
