//! Real HTTP delivery barriers. The test lifecycle controls admission; it does
//! not pretend to measure native VM execution or resource density.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use pvisor_core::ModelCallRequest;
use pvisor_gateway::config::{ModelRoute, ProxyConfig};
use pvisor_gateway::model_wait::{
    INFERENCE_IDLE_HEADER, ModelStreamBuffer, ModelWait, ModelWaitLifecycle,
};
use pvisor_gateway::runtime::in_process::{InProcessGateway, InProcessRuntime};
use pvisor_gateway::{ModelEvent, ModelEventKind};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_stream::wrappers::ReceiverStream;

const LIMIT: Duration = Duration::from_secs(5);
const REPLY: &str = r#"{"id":"reply","object":"chat.completion","model":"test-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
const FIRST: &str = "data: {\"id\":\"reply\",\"object\":\"chat.completion.chunk\",\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n";
const LAST: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

#[derive(Debug)]
struct Admission {
    entered: Notify,
    delivery: Notify,
    cancelled: Notify,
    enter_gate: Semaphore,
    resume_gate: Semaphore,
    entries: AtomicUsize,
    resumes: AtomicUsize,
    cancellations: AtomicUsize,
    fail_enter: bool,
    fail_resume: bool,
    stream_buffer: Option<ModelStreamBuffer>,
    wake: Notify,
    buffering: Notify,
    repeat_batches: bool,
    batches: AtomicUsize,
    drained: Notify,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            entered: Notify::new(),
            delivery: Notify::new(),
            cancelled: Notify::new(),
            enter_gate: Semaphore::new(0),
            resume_gate: Semaphore::new(0),
            entries: AtomicUsize::new(0),
            resumes: AtomicUsize::new(0),
            cancellations: AtomicUsize::new(0),
            fail_enter: false,
            fail_resume: false,
            stream_buffer: None,
            wake: Notify::new(),
            buffering: Notify::new(),
            repeat_batches: false,
            batches: AtomicUsize::new(0),
            drained: Notify::new(),
        }
    }
}

#[derive(Debug)]
struct Lifecycle(Arc<Admission>);
struct Wait(Arc<Admission>);

impl ModelWaitLifecycle for Lifecycle {
    fn reserve(&self, request: ModelCallRequest) -> anyhow::Result<Box<dyn ModelWait>> {
        assert_eq!(request.execution_id.unwrap().as_str(), "wait-execution");
        assert_eq!(request.client_model, "test-model");
        assert!(!request.call_id.is_empty());
        Ok(Box::new(Wait(self.0.clone())))
    }
}

#[async_trait]
impl ModelWait for Wait {
    fn repeat_stream_batches(&self) -> bool {
        self.0.repeat_batches
    }
    async fn before_batch(&mut self) -> anyhow::Result<()> {
        self.0.delivery.notify_one();
        self.0.resume_gate.acquire().await.unwrap().forget();
        anyhow::ensure!(!self.0.fail_resume, "resume rejected");
        self.0.batches.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn after_batch(&mut self) -> anyhow::Result<()> {
        self.0.drained.notify_one();
        Ok(())
    }
    fn stream_buffer(&self) -> Option<ModelStreamBuffer> {
        self.0.stream_buffer
    }
    async fn wait_for_wake(&mut self) {
        self.0.buffering.notify_one();
        self.0.wake.notified().await;
    }
    async fn enter(&mut self) -> anyhow::Result<()> {
        self.0.entries.fetch_add(1, Ordering::SeqCst);
        self.0.entered.notify_one();
        self.0.enter_gate.acquire().await.unwrap().forget();
        anyhow::ensure!(!self.0.fail_enter, "entry rejected");
        Ok(())
    }
    async fn before_delivery(&mut self) -> anyhow::Result<()> {
        self.0.delivery.notify_one();
        self.0.resume_gate.acquire().await.unwrap().forget();
        anyhow::ensure!(!self.0.fail_resume, "resume rejected");
        self.0.resumes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn cancel(&mut self) {
        self.0.cancellations.fetch_add(1, Ordering::SeqCst);
        self.0.cancelled.notify_one();
    }
}

type SupplierReceiver =
    Arc<tokio::sync::Mutex<Option<mpsc::Receiver<Result<Bytes, std::io::Error>>>>>;

struct Fixture {
    events: mpsc::Receiver<ModelEvent>,
    observed: Vec<ModelEvent>,
    proxy: Option<InProcessGateway>,
    upstream: tokio::task::JoinHandle<()>,
    upstream_body: SupplierReceiver,
    body: mpsc::Sender<Result<Bytes, std::io::Error>>,
    received: mpsc::Receiver<(axum::http::HeaderMap, serde_json::Value)>,
    admission: Arc<Admission>,
}

impl Fixture {
    fn events(&mut self) -> &[ModelEvent] {
        while let Ok(event) = self.events.try_recv() {
            self.observed.push(event);
        }
        &self.observed
    }

    async fn wait_events(&mut self, count: usize) {
        tokio::time::timeout(LIMIT, async {
            while self.observed.len() < count {
                self.observed.push(
                    self.events
                        .recv()
                        .await
                        .expect("Gateway stopped before terminal notification"),
                );
            }
        })
        .await
        .unwrap();
    }

    fn assert_stream_outcome(&mut self, complete: bool) {
        let events = self.events();
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0].kind, ModelEventKind::Request);
        assert_eq!(events[0].call_id, events[1].call_id);
        assert_eq!(events[1].kind == ModelEventKind::StreamComplete, complete);
        assert_eq!(
            matches!(events[1].kind, ModelEventKind::Cancelled { .. }),
            !complete
        );
    }

    async fn new(stream: bool, status: StatusCode, admission: Admission, install: bool) -> Self {
        Self::with_controller(
            stream,
            status,
            admission,
            install,
            Arc::new(pvisor_core::PolicyControlController),
        )
        .await
    }

    async fn with_controller(
        stream: bool,
        status: StatusCode,
        admission: Admission,
        install: bool,
        controller: Arc<dyn pvisor_core::ControlController>,
    ) -> Self {
        Self::with_event_capacity(stream, status, admission, install, controller, 32).await
    }

    async fn with_event_capacity(
        stream: bool,
        status: StatusCode,
        admission: Admission,
        install: bool,
        controller: Arc<dyn pvisor_core::ControlController>,
        capacity: usize,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (body, body_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        let body_rx = Arc::new(tokio::sync::Mutex::new(Some(body_rx)));
        let upstream_body = body_rx.clone();
        let (received_tx, received) = mpsc::channel(8);
        let app = Router::new().fallback(move |request: Request| {
            let body_rx = body_rx.clone();
            let received = received_tx.clone();
            async move {
                let (parts, body) = request.into_parts();
                let value = serde_json::from_slice(&to_bytes(body, 4096).await.unwrap()).unwrap();
                received.send((parts.headers, value)).await.unwrap();
                Response::builder()
                    .status(status)
                    .header(
                        "content-type",
                        if stream {
                            "text/event-stream"
                        } else {
                            "application/json"
                        },
                    )
                    .body(Body::from_stream(ReceiverStream::new(
                        body_rx.lock().await.take().unwrap(),
                    )))
                    .unwrap()
            }
        });
        let upstream = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = ProxyConfig {
            listen: "127.0.0.1:0".into(),
            admin_listen: "127.0.0.1:0".into(),
            agent_id: "wait-test".into(),
            session_header: "x-pvisor-session-id".into(),
            network: Default::default(),
            overlay: Default::default(),
            models: vec![ModelRoute {
                name: "test-model".into(),
                upstream: Some(format!("http://{address}/v1")),
                provider: Some("openai".into()),
                api_key: Some("fictitious-key".into()),
                upstream_anthropic: None,
                api_key_env: None,
                forward: None,
            }],
        };
        let admission = Arc::new(admission);
        let (sender, events) = mpsc::channel(capacity);
        let proxy = InProcessGateway::start_with_runtime(
            config,
            InProcessRuntime {
                model_events: Some(sender),
                controller,
                execution_id: Some("wait-execution".into()),
                model_wait: install
                    .then(|| Arc::new(Lifecycle(admission.clone())) as Arc<dyn ModelWaitLifecycle>),
                ..Default::default()
            },
        )
        .unwrap();
        Self {
            events,
            observed: Vec::new(),
            proxy: Some(proxy),
            upstream,
            upstream_body,
            body,
            received,
            admission,
        }
    }

    fn request(
        &self,
        stream: bool,
        headers: &[&str],
        model: &str,
    ) -> tokio::task::JoinHandle<reqwest::Response> {
        self.request_path("/v1/chat/completions", serde_json::json!({"model":model,"stream":stream,"messages":[{"role":"user","content":"hello"}]}), headers)
    }

    fn request_path(
        &self,
        path: &str,
        body: serde_json::Value,
        headers: &[&str],
    ) -> tokio::task::JoinHandle<reqwest::Response> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(LIMIT)
            .build()
            .unwrap();
        let mut request = client
            .post(format!(
                "http://{}{path}",
                self.proxy.as_ref().unwrap().listen
            ))
            .json(&body);
        for header in headers {
            request = request.header(INFERENCE_IDLE_HEADER, *header);
        }
        tokio::spawn(async move { request.send().await.unwrap() })
    }

    async fn upstream_received(&mut self) {
        let (headers, body) = tokio::time::timeout(LIMIT, self.received.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!headers.contains_key(INFERENCE_IDLE_HEADER));
        assert_eq!(headers["authorization"], "Bearer fictitious-key");
        assert_eq!(body["model"], "test-model");
    }

    async fn chunk(&self, text: &'static str) {
        self.body
            .send(Ok(Bytes::from_static(text.as_bytes())))
            .await
            .unwrap();
    }

    fn finish_body(&mut self) {
        drop(std::mem::replace(&mut self.body, mpsc::channel(1).0));
    }

    async fn next_reply(&mut self) {
        let (sender, receiver) = mpsc::channel(8);
        assert!(self.upstream_body.lock().await.replace(receiver).is_none());
        self.body = sender;
    }

    fn stop(&mut self) {
        self.proxy.take().unwrap().shutdown().unwrap();
    }
}

#[tokio::test]
async fn full_or_closed_telemetry_does_not_block_requests_or_shutdown() {
    for closed in [true, false] {
        let mut fixture = Fixture::with_event_capacity(
            false,
            StatusCode::OK,
            Admission::default(),
            true,
            Arc::new(pvisor_core::PolicyControlController),
            1,
        )
        .await;
        if closed {
            fixture.events.close();
        }
        fixture.admission.enter_gate.add_permits(2);
        fixture.admission.resume_gate.add_permits(2);
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(LIMIT)
            .build()
            .unwrap();
        let address = fixture.proxy.as_ref().unwrap().listen.clone();
        for call in 0..2 {
            if call == 1 {
                tokio::time::timeout(LIMIT, fixture.next_reply())
                    .await
                    .unwrap();
            }
            let request = client
                .post(format!("http://{address}/v1/chat/completions"))
                .header("x-pvisor-session-id", "observer-recovery")
                .bearer_auth("synthetic-client-key")
                .json(&serde_json::json!({
                    "model": "test-model",
                    "api_key": "wire-only-observer-marker",
                    "messages": [{"role": "user", "content": "observer-visible-dialogue"}]
                }));
            let response = tokio::spawn(async move { request.send().await.unwrap() });
            fixture.upstream_received().await;
            fixture.chunk(REPLY).await;
            fixture.finish_body();
            let response = tokio::time::timeout(LIMIT, response)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                tokio::time::timeout(LIMIT, response.text())
                    .await
                    .unwrap()
                    .unwrap(),
                REPLY
            );
        }
        let proxy = fixture.proxy.take().unwrap();
        tokio::time::timeout(LIMIT, tokio::task::spawn_blocking(move || proxy.shutdown()))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        fixture.upstream.abort();
        assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
        assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
        let events = fixture.events();
        assert_eq!(events.len(), usize::from(!closed));
        let observed = format!("{events:?}");
        for private in [
            "synthetic-client-key",
            "wire-only-observer-marker",
            "observer-visible-dialogue",
            "observer-recovery",
        ] {
            assert!(!observed.contains(private));
        }
    }
}

#[tokio::test]
async fn http_disconnect_during_wait_does_not_block_the_next_call_or_shutdown() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut fixture = Fixture::new(false, StatusCode::OK, Admission::default(), true).await;
    let address = fixture.proxy.as_ref().unwrap().listen.clone();
    let body = r#"{"model":"test-model","messages":[{"role":"user","content":"hello"}]}"#;
    let mut socket = tokio::time::timeout(LIMIT, tokio::net::TcpStream::connect(&address))
        .await
        .unwrap()
        .unwrap();
    let request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nx-pvisor-session-id: retry-session\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    tokio::time::timeout(LIMIT, socket.write_all(request.as_bytes()))
        .await
        .unwrap()
        .unwrap();
    notified(&fixture.admission.entered).await;
    assert_eq!(fixture.events()[0].kind, ModelEventKind::Request);
    assert!(fixture.received.try_recv().is_err());
    drop(socket);
    notified(&fixture.admission.cancelled).await;
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);

    fixture.admission.enter_gate.add_permits(1);
    fixture.admission.resume_gate.add_permits(1);
    let healthy = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()
        .unwrap()
        .post(format!("http://{address}/v1/chat/completions"))
        .header("x-pvisor-session-id", "retry-session")
        .header("content-type", "application/json")
        .body(body);
    let healthy = tokio::spawn(async move { healthy.send().await.unwrap() });
    fixture.upstream_received().await;
    fixture.chunk(REPLY).await;
    fixture.finish_body();
    let healthy = tokio::time::timeout(LIMIT, healthy).await.unwrap().unwrap();
    assert_eq!(healthy.status(), StatusCode::OK);
    assert_eq!(
        tokio::time::timeout(LIMIT, healthy.text())
            .await
            .unwrap()
            .unwrap(),
        REPLY
    );
    // Establish a fourth and final loopback connection. Its closure witnesses
    // shutdown reaching transport teardown, rather than merely spawning a task.
    let mut admin = tokio::time::timeout(
        LIMIT,
        tokio::net::TcpStream::connect(&fixture.proxy.as_ref().unwrap().admin_listen),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(
        LIMIT,
        admin.write_all(b"GET /admin/status HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    )
    .await
    .unwrap()
    .unwrap();
    let mut first_byte = [0];
    tokio::time::timeout(LIMIT, admin.read_exact(&mut first_byte))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_byte, *b"H");
    let proxy = fixture.proxy.take().unwrap();
    let stopping = tokio::task::spawn_blocking(move || proxy.shutdown());
    let mut remaining = Vec::new();
    let closed = tokio::time::timeout(LIMIT, (&mut admin).take(4096).read_to_end(&mut remaining))
        .await
        .unwrap();
    if let Err(error) = closed {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    assert!(
        remaining.len() < 4096,
        "must observe closure, not a read cap"
    );
    drop(admin);
    tokio::time::timeout(LIMIT, stopping)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    fixture.upstream.abort();
    assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
    assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
    let events = fixture.events();
    assert_eq!(events.len(), 4);
    assert!(matches!(events[1].kind, ModelEventKind::Cancelled { .. }));
    assert_eq!(events[3].kind, ModelEventKind::Response);
    for (request, terminal) in [(0, 1), (2, 3)] {
        assert_eq!(events[request].kind, ModelEventKind::Request);
        assert_eq!(events[terminal].call_id, events[request].call_id);
    }
    assert_ne!(events[0].call_id, events[2].call_id);
}

#[tokio::test]
async fn malformed_request_upload_is_bad_request_before_admission_and_recovers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut fixture = Fixture::new(false, StatusCode::OK, Admission::default(), true).await;
    let address = fixture.proxy.as_ref().unwrap().listen.clone();
    let mut socket = tokio::time::timeout(LIMIT, tokio::net::TcpStream::connect(&address))
        .await
        .unwrap()
        .unwrap();
    // A valid first chunk followed by an invalid chunk size fails the actual
    // request body reader, rather than the JSON parser or a response stream.
    let request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\nnot-a-size\r\n"
    );
    tokio::time::timeout(LIMIT, socket.write_all(request.as_bytes()))
        .await
        .unwrap()
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(LIMIT, (&mut socket).take(4096).read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    drop(socket);
    // Finish owned tasks before asserting the failure classification.
    assert!(fixture.received.try_recv().is_err());
    assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 0);
    assert!(fixture.events().is_empty());
    fixture.admission.enter_gate.add_permits(1);
    fixture.admission.resume_gate.add_permits(1);
    let healthy = fixture.request(false, &[], "test-model");
    fixture.upstream_received().await;
    fixture.chunk(REPLY).await;
    fixture.finish_body();
    let healthy = tokio::time::timeout(LIMIT, healthy).await.unwrap().unwrap();
    assert_eq!(healthy.status(), StatusCode::OK);
    assert_eq!(
        tokio::time::timeout(LIMIT, healthy.text())
            .await
            .unwrap()
            .unwrap(),
        REPLY
    );
    let proxy = fixture.proxy.take().unwrap();
    tokio::time::timeout(LIMIT, tokio::task::spawn_blocking(move || proxy.shutdown()))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    fixture.upstream.abort();
    assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
    assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
    let events = fixture.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == ModelEventKind::Response)
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind, ModelEventKind::Cancelled { .. }))
    );
    assert!(
        response.starts_with(b"HTTP/1.1 400 "),
        "body read failure must not be reported as oversized: {}",
        String::from_utf8_lossy(&response)
    );
}

#[tokio::test]
async fn passthrough_delivers_more_than_64_mib_without_a_transcript() {
    let mut fixture = Fixture::new(true, StatusCode::OK, Admission::default(), false).await;
    let frame = Bytes::from(format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices":[{"index":0,"delta":{"content":"x".repeat(128 * 1024)}}]
        })
    ));
    const FRAMES: usize = 512;
    let url = format!(
        "http://{}/v1/chat/completions",
        fixture.proxy.as_ref().unwrap().listen
    );
    let mut response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap()
        .post(url)
        .json(&serde_json::json!({"model":"test-model","stream":true,"messages":[]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    fixture.upstream_received().await;
    let sender = std::mem::replace(&mut fixture.body, mpsc::channel(1).0);
    let send = async {
        for _ in 0..FRAMES {
            sender.send(Ok(frame.clone())).await.unwrap();
        }
        sender
            .send(Ok(Bytes::from_static(LAST.as_bytes())))
            .await
            .unwrap();
        drop(sender);
    };
    let receive = async {
        let mut received = 0;
        while let Some(chunk) = response.chunk().await.unwrap() {
            let mut rest = chunk.as_ref();
            while !rest.is_empty() {
                let expected = if received < frame.len() * FRAMES {
                    &frame[received % frame.len()..]
                } else {
                    &LAST.as_bytes()[received - frame.len() * FRAMES..]
                };
                let n = expected.len().min(rest.len());
                assert!(
                    n > 0 && expected[..n] == rest[..n],
                    "wire mismatch at {received}"
                );
                received += n;
                rest = &rest[n..];
            }
        }
        assert_eq!(received, frame.len() * FRAMES + LAST.len());
        assert!(received > 64 * 1024 * 1024);
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(send, receive);
    })
    .await
    .unwrap();
    fixture.wait_events(2).await;
    fixture.assert_stream_outcome(true);
    fixture.stop();
    fixture.upstream.abort();
    let _ = (&mut fixture.upstream).await;
}

#[tokio::test]
async fn repeated_stream_requires_protocol_terminal_even_after_done() {
    for valid in [false, true] {
        let mut fixture = Fixture::new(
            true,
            StatusCode::OK,
            Admission {
                repeat_batches: true,
                stream_buffer: Some(ModelStreamBuffer {
                    max_bytes: 32,
                    max_wait: Duration::from_millis(100),
                }),
                ..Default::default()
            },
            true,
        )
        .await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.admission.resume_gate.add_permits(20);
        let response = fixture.request(true, &[], "test-model");
        fixture.upstream_received().await;
        fixture.chunk(FIRST).await;
        fixture
            .chunk(if valid { LAST } else { "data: [DONE]\n\n" })
            .await;
        fixture.finish_body();
        let response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        let body = tokio::time::timeout(LIMIT, response.text()).await.unwrap();
        if valid {
            assert_eq!(body.unwrap(), format!("{FIRST}{LAST}"));
        }
        fixture.wait_events(2).await;
        fixture.assert_stream_outcome(valid);
    }
}

#[tokio::test]
async fn partial_supplier_stream_failure_never_commits_a_completed_response() {
    for (install, repeat) in [(false, false), (true, false), (true, true)] {
        for transport_error in [false, true] {
            let mut fixture = Fixture::new(
                true,
                StatusCode::OK,
                Admission {
                    repeat_batches: repeat,
                    stream_buffer: Some(ModelStreamBuffer {
                        max_bytes: 1,
                        max_wait: Duration::from_millis(100),
                    }),
                    ..Default::default()
                },
                install,
            )
            .await;
            fixture.admission.enter_gate.add_permits(1);
            fixture.admission.resume_gate.add_permits(20);
            let response = fixture.request(true, &[], "test-model");
            fixture.upstream_received().await;
            fixture.chunk(FIRST).await;
            let mut response = tokio::time::timeout(LIMIT, response)
                .await
                .unwrap()
                .unwrap();
            // Force an actual delivered prefix before the supplier fails. Without
            // this handshake Hyper can discard queued bytes with the body error.
            receive_first(&mut response).await;
            if transport_error {
                fixture
                    .body
                    .send(Err(std::io::Error::other("injected mid-stream failure")))
                    .await
                    .unwrap();
            } else {
                fixture.chunk("data: {\"choices\":[").await;
                fixture.finish_body();
            }
            assert!(
                tokio::time::timeout(LIMIT, response.text())
                    .await
                    .unwrap()
                    .is_err(),
                "install={install}, repeat={repeat}, transport_error={transport_error}"
            );
            fixture.wait_events(2).await;
            fixture.stop();
            fixture.assert_stream_outcome(false);
            fixture.upstream.abort();
            assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
        }
    }
}

#[tokio::test]
async fn disconnect_after_stream_prefix_cancels_repeated_wait_and_supplier_read() {
    for blocked_resume in [false, true] {
        disconnect_after_prefix(blocked_resume).await;
    }
}

async fn disconnect_after_prefix(blocked_resume: bool) {
    let mut fixture = Fixture::new(
        true,
        StatusCode::OK,
        Admission {
            repeat_batches: true,
            stream_buffer: Some(ModelStreamBuffer {
                max_bytes: 1,
                max_wait: Duration::from_secs(1),
            }),
            ..Default::default()
        },
        true,
    )
    .await;
    fixture.admission.enter_gate.add_permits(1);
    fixture.admission.resume_gate.add_permits(1);
    let response = fixture.request(true, &[], "test-model");
    fixture.upstream_received().await;
    fixture.chunk(FIRST).await;
    let mut response = tokio::time::timeout(LIMIT, response)
        .await
        .unwrap()
        .unwrap();
    receive_first(&mut response).await;
    notified(&fixture.admission.delivery).await;
    notified(&fixture.admission.drained).await;
    if blocked_resume {
        // Put the next batch inside its native resume callback, not merely
        // inside the supplier read, before closing the downstream connection.
        fixture.chunk(FIRST).await;
        notified(&fixture.admission.delivery).await;
    }
    drop(response);
    notified(&fixture.admission.cancelled).await;
    // No EOF or supplier error is sent: dropping the client must release the
    // upstream body on its own, not wait for the read-inactivity timeout.
    tokio::time::timeout(LIMIT, fixture.body.closed())
        .await
        .unwrap();
    fixture.stop();
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
    fixture.assert_stream_outcome(false);
    fixture.upstream.abort();
    assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
}

async fn receive_first(response: &mut reqwest::Response) {
    let prefix = tokio::time::timeout(LIMIT, async {
        let mut prefix = Vec::new();
        while prefix.len() < FIRST.len() {
            prefix.extend(response.chunk().await.unwrap().unwrap());
            assert!(prefix.len() <= FIRST.len());
        }
        prefix
    })
    .await
    .unwrap();
    assert_eq!(prefix, FIRST.as_bytes());
}

#[tokio::test]
async fn disconnect_after_protocol_terminal_before_http_eof_allows_same_session_recovery() {
    for (install, repeat) in [(false, false), (true, false), (true, true)] {
        let mut fixture = Fixture::new(
            true,
            StatusCode::OK,
            Admission {
                repeat_batches: repeat,
                stream_buffer: Some(ModelStreamBuffer {
                    max_bytes: 1,
                    // Only byte/EOF handshakes should end batches in this test.
                    max_wait: Duration::from_secs(30),
                }),
                ..Default::default()
            },
            install,
        )
        .await;
        fixture.admission.enter_gate.add_permits(2);
        fixture.admission.resume_gate.add_permits(8);
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(LIMIT)
            .build()
            .unwrap();
        let address = fixture.proxy.as_ref().unwrap().listen.clone();
        let request = || {
            client
                .post(format!("http://{address}/v1/chat/completions"))
                .header("x-pvisor-session-id", "terminal-disconnect")
                .json(&serde_json::json!({
                    "model":"test-model", "stream":true,
                    "messages":[{"role":"user","content":"hello"}]
                }))
        };
        let pending = request();
        let pending = tokio::spawn(async move { pending.send().await.unwrap() });
        fixture.upstream_received().await;
        if install {
            notified(&fixture.admission.buffering).await;
        }
        tokio::time::timeout(LIMIT, fixture.chunk(FIRST))
            .await
            .unwrap();
        let mut response = tokio::time::timeout(LIMIT, pending).await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        receive_first(&mut response).await;
        if repeat {
            notified(&fixture.admission.drained).await;
            notified(&fixture.admission.buffering).await;
        }
        tokio::time::timeout(LIMIT, fixture.chunk(LAST))
            .await
            .unwrap();
        let terminal = tokio::time::timeout(LIMIT, async {
            let mut bytes = Vec::new();
            while bytes.len() < LAST.len() {
                bytes.extend(response.chunk().await.unwrap().unwrap());
                assert!(bytes.len() <= LAST.len());
            }
            bytes
        })
        .await
        .unwrap();
        assert_eq!(terminal, LAST.as_bytes());
        if repeat {
            notified(&fixture.admission.drained).await;
            // Confirm the next supplier read is active after the terminal batch,
            // not merely that its output was enqueued.
            notified(&fixture.admission.buffering).await;
        }
        assert!(!fixture.body.is_closed());
        assert!(
            !fixture
                .events()
                .iter()
                .any(|event| event.kind == ModelEventKind::StreamComplete)
        );
        // The supplier remains open after valid finish_reason + [DONE].
        // Only the actual downstream connection drop may release this body.
        drop(response);
        tokio::time::timeout(LIMIT, fixture.body.closed())
            .await
            .unwrap();
        if repeat {
            notified(&fixture.admission.cancelled).await;
        }
        assert_eq!(
            fixture.admission.cancellations.load(Ordering::SeqCst),
            usize::from(repeat)
        );
        assert_eq!(
            fixture.admission.resumes.load(Ordering::SeqCst),
            usize::from(install && !repeat)
        );

        // Reuse the same Gateway and session before shutdown.
        tokio::time::timeout(LIMIT, fixture.next_reply())
            .await
            .unwrap();
        let healthy = request();
        let healthy = tokio::spawn(async move { healthy.send().await.unwrap() });
        fixture.upstream_received().await;
        tokio::time::timeout(LIMIT, fixture.chunk(FIRST))
            .await
            .unwrap();
        tokio::time::timeout(LIMIT, fixture.chunk(LAST))
            .await
            .unwrap();
        fixture.finish_body();
        let healthy = tokio::time::timeout(LIMIT, healthy).await.unwrap().unwrap();
        assert_eq!(healthy.status(), StatusCode::OK);
        assert_eq!(
            tokio::time::timeout(LIMIT, healthy.text())
                .await
                .unwrap()
                .unwrap(),
            format!("{FIRST}{LAST}")
        );
        fixture.wait_events(4).await;
        {
            let events = fixture.events();
            assert_eq!(
                events.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [
                    ModelEventKind::Request,
                    ModelEventKind::Cancelled {
                        reason: "client_disconnected",
                        bytes_received: FIRST.len() + LAST.len()
                    },
                    ModelEventKind::Request,
                    ModelEventKind::StreamComplete,
                ],
                "install={install}, repeat={repeat}"
            );
            for (request, terminal) in [(0, 1), (2, 3)] {
                assert_eq!(events[terminal].call_id, events[request].call_id);
            }
            assert_ne!(events[0].call_id, events[2].call_id);
        }
        assert_eq!(
            fixture.admission.entries.load(Ordering::SeqCst),
            2 * usize::from(install)
        );
        assert_eq!(
            fixture.admission.resumes.load(Ordering::SeqCst),
            usize::from(install) * if repeat { 1 } else { 2 }
        );
        assert_eq!(
            fixture.admission.cancellations.load(Ordering::SeqCst),
            usize::from(repeat)
        );
        let proxy = fixture.proxy.take().unwrap();
        tokio::time::timeout(LIMIT, tokio::task::spawn_blocking(move || proxy.shutdown()))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        // Draining must not add a second terminal or re-cancel a retired guard.
        assert_eq!(fixture.events().len(), 4);
        assert_eq!(
            fixture.admission.cancellations.load(Ordering::SeqCst),
            usize::from(repeat)
        );
        fixture.upstream.abort();
        assert!(
            tokio::time::timeout(LIMIT, &mut fixture.upstream)
                .await
                .unwrap()
                .unwrap_err()
                .is_cancelled()
        );
    }
}

#[tokio::test]
async fn messages_bridge_tool_stream_interruptions_never_fabricate_success() {
    const TOOL_FIRST: &str = concat!(
        "data: {\"id\":\"tool-reply\",\"model\":\"test-model\",\"choices\":[",
        "{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",",
        "\"type\":\"function\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"cmd\\\":\"}}]}}]}\n\n"
    );
    const TOOL_LAST: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
        "\"function\":{\"arguments\":\"\\\"pwd\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    for (install, repeat) in [(false, false), (true, false), (true, true)] {
        for outcome in [
            "truncated",
            "done_without_finish",
            "transport_error",
            "terminal_then_error",
            "disconnect",
            "complete",
        ] {
            let mut fixture = Fixture::new(
                true,
                StatusCode::OK,
                Admission {
                    repeat_batches: repeat,
                    stream_buffer: Some(ModelStreamBuffer {
                        max_bytes: 1,
                        max_wait: Duration::from_millis(100),
                    }),
                    ..Default::default()
                },
                install,
            )
            .await;
            let mut request = fixture.request_path(
                "/v1/messages",
                serde_json::json!({
                    "model":"test-model", "stream":true, "max_tokens":64,
                    "messages":[{"role":"user","content":"run pwd"}],
                    "tools":[{"name":"shell","input_schema":{
                        "type":"object","properties":{"cmd":{"type":"string"}}
                    }}]
                }),
                &[],
            );
            fixture.admission.enter_gate.add_permits(1);
            fixture.upstream_received().await;
            fixture.chunk(TOOL_FIRST).await;
            if install {
                notified(&fixture.admission.delivery).await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(25), &mut request)
                        .await
                        .is_err(),
                    "headers escaped the initial resume barrier"
                );
                fixture.admission.resume_gate.add_permits(20);
            }
            let mut response = tokio::time::timeout(LIMIT, request).await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let mut wire = Vec::new();
            tokio::time::timeout(LIMIT, async {
                while !message_events(&wire)
                    .iter()
                    .any(|event| event["delta"]["partial_json"].as_str() == Some("{\"cmd\":"))
                {
                    wire.extend(response.chunk().await.unwrap().unwrap());
                    assert!(wire.len() < 4096);
                }
            })
            .await
            .unwrap();
            let prefix = message_events(&wire);
            assert!(prefix.iter().any(|event| {
                event["content_block"]["type"] == "tool_use"
                    && event["content_block"]["id"] == "call-1"
                    && event["content_block"]["name"] == "shell"
            }));
            assert_no_message_terminal(&prefix);

            if outcome == "disconnect" {
                drop(response);
                if install && repeat {
                    notified(&fixture.admission.cancelled).await;
                }
                tokio::time::timeout(LIMIT, fixture.body.closed())
                    .await
                    .unwrap();
            } else {
                match outcome {
                    "truncated" => {
                        fixture.chunk("data: {\"choices\":[").await;
                        fixture.finish_body();
                    }
                    "done_without_finish" => {
                        fixture.chunk("data: [DONE]\n\n").await;
                        fixture.finish_body();
                    }
                    "transport_error" => fixture
                        .body
                        .send(Err(std::io::Error::other("injected tool stream failure")))
                        .await
                        .unwrap(),
                    "terminal_then_error" => {
                        fixture.chunk(TOOL_LAST).await;
                        tokio::time::timeout(LIMIT, async {
                            while !message_events(&wire).iter().any(|event| {
                                event["delta"]["partial_json"].as_str() == Some("\"pwd\"}")
                            }) {
                                wire.extend(response.chunk().await.unwrap().unwrap());
                                assert!(wire.len() < 4096);
                            }
                        })
                        .await
                        .unwrap();
                        // A supplier finish_reason/[DONE] does not substitute for
                        // clean HTTP EOF. The renderer must still withhold success.
                        assert_no_message_terminal(&message_events(&wire));
                        fixture
                            .body
                            .send(Err(std::io::Error::other(
                                "failure after protocol terminal",
                            )))
                            .await
                            .unwrap();
                    }
                    "complete" => {
                        fixture.chunk(TOOL_LAST).await;
                        fixture.finish_body();
                    }
                    _ => unreachable!(),
                }
                let failed = tokio::time::timeout(LIMIT, async {
                    loop {
                        match response.chunk().await {
                            Ok(Some(chunk)) => {
                                wire.extend(chunk);
                                assert!(wire.len() < 4096);
                            }
                            Ok(None) => break false,
                            Err(_) => break true,
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(failed, outcome != "complete", "{outcome}");
                let events = message_events(&wire);
                if outcome == "complete" {
                    for kind in ["content_block_stop", "message_delta", "message_stop"] {
                        assert_eq!(
                            events.iter().filter(|event| event["type"] == kind).count(),
                            1,
                            "{kind}: {events:?}"
                        );
                    }
                    let arguments: String = events
                        .iter()
                        .filter_map(|event| event["delta"]["partial_json"].as_str())
                        .collect();
                    assert_eq!(arguments, "{\"cmd\":\"pwd\"}");
                    assert!(
                        events
                            .iter()
                            .any(|event| event["delta"]["stop_reason"] == "tool_use")
                    );
                } else {
                    assert_no_message_terminal(&events);
                }
            }
            fixture.wait_events(2).await;
            fixture.stop();
            let complete = outcome == "complete";
            fixture.assert_stream_outcome(complete);
            let cancelled = install
                && repeat
                && matches!(
                    outcome,
                    "transport_error" | "terminal_then_error" | "disconnect"
                );
            assert_eq!(
                fixture.admission.entries.load(Ordering::SeqCst),
                usize::from(install)
            );
            assert_eq!(
                fixture.admission.batches.load(Ordering::SeqCst) > 0,
                install && repeat
            );
            assert_eq!(
                fixture.admission.cancellations.load(Ordering::SeqCst),
                usize::from(cancelled)
            );
            assert_eq!(
                fixture.admission.resumes.load(Ordering::SeqCst),
                usize::from(install && !cancelled)
            );
            fixture.upstream.abort();
            assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
        }
    }
}

fn message_events(wire: &[u8]) -> Vec<serde_json::Value> {
    std::str::from_utf8(wire)
        .unwrap()
        .split("\n\n")
        .filter_map(|frame| frame.lines().find_map(|line| line.strip_prefix("data: ")))
        .filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}

fn assert_no_message_terminal(events: &[serde_json::Value]) {
    assert!(!events.iter().any(|event| matches!(
        event["type"].as_str(),
        Some("content_block_stop" | "message_delta" | "message_stop")
    )));
}

#[tokio::test]
async fn socket_disconnect_before_headers_cancels_pending_handler_without_shutdown() {
    use tokio::io::AsyncWriteExt;

    for repeat in [false, true] {
        for phase in ["entry", "buffering", "resume"] {
            let mut fixture = Fixture::new(
                true,
                StatusCode::OK,
                Admission {
                    repeat_batches: repeat,
                    stream_buffer: Some(ModelStreamBuffer {
                        max_bytes: 1,
                        max_wait: Duration::from_secs(30),
                    }),
                    ..Default::default()
                },
                true,
            )
            .await;
            let address = fixture.proxy.as_ref().unwrap().listen.clone();
            let mut socket = tokio::time::timeout(LIMIT, tokio::net::TcpStream::connect(&address))
                .await
                .unwrap()
                .unwrap();
            let body = r#"{"model":"test-model","stream":true,"messages":[{"role":"user","content":"hello"}]}"#;
            let request = format!(
                "POST /v1/chat/completions HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            tokio::time::timeout(LIMIT, socket.write_all(request.as_bytes()))
                .await
                .unwrap()
                .unwrap();
            notified(&fixture.admission.entered).await;
            if phase != "entry" {
                fixture.admission.enter_gate.add_permits(1);
                fixture.upstream_received().await;
                // This notification comes from read_prefix's polled wake future,
                // so supplier receipt alone cannot masquerade as active buffering.
                notified(&fixture.admission.buffering).await;
                if phase == "resume" {
                    fixture.chunk(FIRST).await;
                    notified(&fixture.admission.delivery).await;
                }
            }
            // Drop the actual TCP connection, not merely a request JoinHandle.
            // Entry/resume gates remain closed and no supplier EOF/error is sent.
            drop(socket);
            notified(&fixture.admission.cancelled).await;
            if phase == "entry" {
                assert!(fixture.received.try_recv().is_err());
            } else {
                tokio::time::timeout(LIMIT, fixture.body.closed())
                    .await
                    .unwrap();
            }
            fixture.wait_events(2).await;
            // Cancellation and supplier release above must happen while Gateway
            // is still running. Only now perform separately bounded teardown.
            let proxy = fixture.proxy.take().unwrap();
            tokio::time::timeout(LIMIT, tokio::task::spawn_blocking(move || proxy.shutdown()))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
            assert_eq!(fixture.admission.batches.load(Ordering::SeqCst), 0);
            fixture.assert_stream_outcome(false);
            fixture.upstream.abort();
            assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            proxy.shutdown().unwrap();
        }
        self.upstream.abort();
    }
}

async fn notified(notify: &Notify) {
    tokio::time::timeout(LIMIT, notify.notified())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_waits_for_first_body_then_resume_before_headers_and_preserves_every_chunk() {
    let mut fixture = Fixture::new(true, StatusCode::OK, Admission::default(), true).await;
    let mut response = fixture.request(true, &[], "test-model");
    notified(&fixture.admission.entered).await;
    assert!(fixture.received.try_recv().is_err()); // No supplier dispatch before pause confirmation.
    fixture.admission.enter_gate.add_permits(1);
    fixture.upstream_received().await;
    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            fixture.admission.delivery.notified()
        )
        .await
        .is_err()
    );
    fixture.chunk(FIRST).await;
    notified(&fixture.admission.delivery).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut response)
            .await
            .is_err()
    );
    fixture.admission.resume_gate.add_permits(1);
    let mut response = tokio::time::timeout(LIMIT, response)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let first = response.chunk().await.unwrap().unwrap();
    assert_eq!(first, FIRST);
    // The remaining stream must stay live, rather than being eagerly buffered.
    fixture.chunk(LAST).await;
    fixture.finish_body();
    assert_eq!(response.chunk().await.unwrap().unwrap(), LAST);
    assert!(response.chunk().await.unwrap().is_none());
    fixture.stop();
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn buffered_success_and_supplier_error_hold_the_barrier_until_body_eof() {
    for status in [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS] {
        let mut fixture = Fixture::new(false, status, Admission::default(), true).await;
        let mut response = fixture.request(false, &[], "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.upstream_received().await;
        fixture
            .chunk(if status.is_success() {
                REPLY
            } else {
                r#"{"error":{"message":"retry later"}}"#
            })
            .await;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(50),
                fixture.admission.delivery.notified()
            )
            .await
            .is_err()
        );
        fixture.finish_body();
        notified(&fixture.admission.delivery).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut response)
                .await
                .is_err()
        );
        fixture.admission.resume_gate.add_permits(1);
        let response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), status);
        let bytes = response.bytes().await.unwrap();
        assert!(
            std::str::from_utf8(&bytes)
                .unwrap()
                .contains(if status.is_success() {
                    "ok"
                } else {
                    "retry later"
                })
        );
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_host_lifecycle_keeps_forwarding_regardless_of_legacy_header() {
    for headers in [vec![], vec!["false"], vec!["true"]] {
        let mut fixture = Fixture::new(true, StatusCode::OK, Admission::default(), false).await;
        let response = fixture.request(true, &headers, "test-model");
        fixture.upstream_received().await;
        // Without an active inference-wait lifecycle, headers do not wait for tokens.
        let mut response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        fixture.chunk(FIRST).await;
        assert_eq!(response.chunk().await.unwrap().unwrap(), FIRST);
        fixture.chunk(LAST).await;
        fixture.finish_body();
        assert_eq!(response.chunk().await.unwrap().unwrap(), LAST);
        assert!(response.chunk().await.unwrap().is_none());
        assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 0);
        fixture.stop();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_calls_never_reserve_or_reach_supplier() {
    let mut fixture = Fixture::new(true, StatusCode::OK, Admission::default(), true).await;
    for (headers, model, status) in [
        (vec![], "forbidden-model", StatusCode::BAD_GATEWAY),
        (vec!["false"], "forbidden-model", StatusCode::BAD_GATEWAY),
    ] {
        assert_eq!(
            fixture
                .request(true, &headers, model)
                .await
                .unwrap()
                .status(),
            status
        );
    }
    assert!(fixture.received.try_recv().is_err());
    assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 0);
    #[derive(Debug)]
    struct DenyModel;
    impl pvisor_core::ControlController for DenyModel {
        fn authorize(
            &self,
            request: pvisor_core::ControlRequest<'_>,
        ) -> pvisor_core::ControlDecision {
            match request {
                pvisor_core::ControlRequest::Model { .. } => pvisor_core::ControlDecision::denied(
                    pvisor_core::ControlReason::ModelNotAllowed,
                ),
                request => pvisor_core::PolicyControlController.authorize(request),
            }
        }
    }
    let mut denied = Fixture::with_controller(
        true,
        StatusCode::OK,
        Admission::default(),
        true,
        Arc::new(DenyModel),
    )
    .await;
    assert_eq!(
        denied
            .request(true, &[], "test-model")
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(denied.received.try_recv().is_err());
    assert_eq!(denied.admission.entries.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_cancels_once_during_entry_upstream_wait_and_resume_admission() {
    for phase in 0..3 {
        let mut fixture = Fixture::new(true, StatusCode::OK, Admission::default(), true).await;
        let response = fixture.request(true, &[], "test-model");
        notified(&fixture.admission.entered).await;
        if phase > 0 {
            fixture.admission.enter_gate.add_permits(1);
            fixture.upstream_received().await;
        }
        if phase > 1 {
            fixture.chunk(FIRST).await;
            notified(&fixture.admission.delivery).await;
        }
        fixture.stop();
        notified(&fixture.admission.cancelled).await;
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
        assert!(response.await.unwrap().status().is_server_error());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_entry_or_resume_never_delivers_supplier_reply_and_cancels_once() {
    for fail_enter in [true, false] {
        let mut fixture = Fixture::new(
            true,
            StatusCode::OK,
            Admission {
                fail_enter,
                fail_resume: !fail_enter,
                ..Default::default()
            },
            true,
        )
        .await;
        let response = fixture.request(true, &[], "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        if !fail_enter {
            fixture.upstream_received().await;
            fixture.chunk(FIRST).await;
            notified(&fixture.admission.delivery).await;
            fixture.admission.resume_gate.add_permits(1);
        }
        let response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        assert!(response.status().is_server_error());
        assert!(
            !response
                .text()
                .await
                .unwrap()
                .contains("chat.completion.chunk")
        );
        notified(&fixture.admission.cancelled).await;
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_supplier_eof_boundaries_record_failure_and_allow_the_next_call() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Unlike an Axum body error, these are actual incomplete HTTP messages.
    // Each fault is followed by a healthy reply on the same frozen route.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move {
        for fault in 0..3 {
            for healthy in [false, true] {
                tokio::time::timeout(LIMIT, async {
                    let (mut socket, peer) = listener.accept().await.unwrap();
                    assert!(peer.ip().is_loopback());
                    // Read through the complete upload before injecting EOF.
                    // Byte-at-a-time headers avoid consuming body bytes early.
                    let mut headers = Vec::new();
                    while !headers.ends_with(b"\r\n\r\n") {
                        assert!(headers.len() < 4096);
                        headers.push(socket.read_u8().await.unwrap());
                    }
                    let headers = String::from_utf8(headers).unwrap();
                    assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    assert!(length <= 4096);
                    let mut body = vec![0; length];
                    socket.read_exact(&mut body).await.unwrap();
                    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["model"], "test-model");
                    assert_eq!(body["stream"], false);
                    if healthy {
                        socket
                            .write_all(
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{REPLY}",
                                    REPLY.len()
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    } else {
                        let wire: &[u8] = match fault {
                            0 => b"",
                            1 => b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Len",
                            2 => b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 128\r\nConnection: close\r\n\r\n{\"id\":\"partial",
                            _ => unreachable!(),
                        };
                        socket.write_all(wire).await.unwrap();
                    }
                    socket.shutdown().await.unwrap();
                })
                .await
                .expect("bounded raw supplier exchange");
            }
        }
    });
    // Abort on panic too; the happy path explicitly joins the six exchanges.
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let mut upstream = AbortOnDrop(upstream);
    let admission = Arc::new(Admission::default());
    admission.enter_gate.add_permits(6);
    admission.resume_gate.add_permits(6);
    let (sender, mut receiver) = mpsc::channel(16);
    let config = ProxyConfig {
        listen: "127.0.0.1:0".into(),
        admin_listen: "127.0.0.1:0".into(),
        agent_id: "raw-eof-test".into(),
        session_header: "x-pvisor-session-id".into(),
        network: Default::default(),
        overlay: Default::default(),
        models: vec![ModelRoute {
            name: "test-model".into(),
            upstream: Some(format!("http://{address}/v1")),
            provider: Some("openai".into()),
            api_key: Some("fictitious-key".into()),
            upstream_anthropic: None,
            api_key_env: None,
            forward: None,
        }],
    };
    let proxy = InProcessGateway::start_with_runtime(
        config,
        InProcessRuntime {
            model_events: Some(sender),
            execution_id: Some("wait-execution".into()),
            model_wait: Some(Arc::new(Lifecycle(admission.clone()))),
            ..Default::default()
        },
    )
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()
        .unwrap();
    for fault in 0..3 {
        for healthy in [false, true] {
            tokio::time::timeout(LIMIT, async {
                let response = client
                    .post(format!("http://{}/v1/chat/completions", proxy.listen))
                    .header("x-pvisor-session-id", "raw-eof-same-session")
                    .json(&serde_json::json!({
                        "model": "test-model",
                        "stream": false,
                        "messages": [{"role":"user","content":"hello"}]
                    }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    if healthy {
                        StatusCode::OK
                    } else {
                        StatusCode::BAD_GATEWAY
                    },
                    "fault={fault}, healthy={healthy}"
                );
                let body = response.bytes().await.unwrap();
                if healthy {
                    assert_eq!(body.as_ref(), REPLY.as_bytes());
                } else {
                    assert!(!body.windows(b"partial".len()).any(|w| w == b"partial"));
                }
            })
            .await
            .expect("Gateway must terminate each call without shutdown");
        }
    }
    tokio::time::timeout(LIMIT, &mut upstream.0)
        .await
        .unwrap()
        .unwrap();
    // This is a drain check, not the mechanism used to end any HTTP request.
    tokio::time::timeout(LIMIT, tokio::task::spawn_blocking(move || proxy.shutdown()))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(admission.entries.load(Ordering::SeqCst), 6);
    assert_eq!(admission.resumes.load(Ordering::SeqCst), 6);
    assert_eq!(admission.cancellations.load(Ordering::SeqCst), 0);
    let events: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
    assert_eq!(events.len(), 12);
    let (pairs, remainder) = events.as_chunks::<2>();
    assert!(remainder.is_empty());
    for (index, pair) in pairs.iter().enumerate() {
        assert_eq!(pair[0].kind, ModelEventKind::Request);
        assert_eq!(pair[1].call_id, pair[0].call_id);
        if index % 2 == 0 {
            let reason = if index == 4 {
                "upstream_read_failed"
            } else {
                "upstream_connect_failed"
            };
            assert_eq!(
                pair[1].kind,
                ModelEventKind::Cancelled {
                    reason,
                    bytes_received: 0
                }
            );
        } else {
            assert_eq!(pair[1].kind, ModelEventKind::Response);
        }
    }
    let request_ids: std::collections::HashSet<_> =
        pairs.iter().map(|pair| &pair[0].call_id).collect();
    assert_eq!(request_ids.len(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supplier_connect_or_body_failure_reacquires_admission_before_gateway_error() {
    for connect_failure in [true, false] {
        let mut fixture = Fixture::new(false, StatusCode::OK, Admission::default(), true).await;
        if connect_failure {
            fixture.upstream.abort();
            assert!((&mut fixture.upstream).await.unwrap_err().is_cancelled());
        }
        let mut response = fixture.request(false, &[], "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        if !connect_failure {
            fixture.upstream_received().await;
            fixture.chunk(REPLY).await;
            fixture
                .body
                .send(Err(std::io::Error::other("injected supplier failure")))
                .await
                .unwrap();
        }
        notified(&fixture.admission.delivery).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut response)
                .await
                .is_err()
        );
        fixture.admission.resume_gate.add_permits(1);
        let response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(!response.text().await.unwrap().contains("chat.completion\""));
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridged_messages_stream_and_buffered_reply_preserve_the_delivery_barrier() {
    for stream in [false, true] {
        let mut fixture = Fixture::new(stream, StatusCode::OK, Admission::default(), true).await;
        let mut response = fixture.request_path(
            "/v1/messages",
            serde_json::json!({
                "model":"test-model", "stream":stream, "max_tokens":64,
                "messages":[{"role":"user","content":"hello"}]
            }),
            &[],
        );
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.upstream_received().await;
        fixture.chunk(if stream { FIRST } else { REPLY }).await;
        if !stream {
            fixture.finish_body();
        }
        notified(&fixture.admission.delivery).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut response)
                .await
                .is_err()
        );
        fixture.admission.resume_gate.add_permits(1);
        let response = tokio::time::timeout(LIMIT, response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        if stream {
            fixture.chunk(LAST).await;
            fixture.finish_body();
        }
        let text = response.text().await.unwrap();
        if stream {
            for event in ["message_start", "content_block_delta", "message_stop"] {
                assert!(text.contains(event), "{text}");
            }
        } else {
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["type"], "message");
            assert_eq!(value["content"][0]["text"], "ok");
        }
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_observation_ignores_absent_false_invalid_and_duplicate_legacy_headers() {
    for headers in [vec![], vec!["false"], vec!["yes"], vec!["true", "true"]] {
        let mut fixture = Fixture::new(false, StatusCode::OK, Admission::default(), true).await;
        let response = fixture.request(false, &headers, "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.upstream_received().await;
        fixture.chunk(REPLY).await;
        fixture.finish_body();
        notified(&fixture.admission.delivery).await;
        assert!(!response.is_finished());
        fixture.admission.resume_gate.add_permits(1);
        assert_eq!(response.await.unwrap().status(), StatusCode::OK);
        assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 1);
    }
}

fn buffered_admission(max_bytes: usize, max_wait: Duration) -> Admission {
    Admission {
        stream_buffer: Some(ModelStreamBuffer {
            max_bytes,
            max_wait,
        }),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn buffered_stream_eof_and_size_limit_still_wait_for_resume_and_preserve_bytes() {
    for size_limit in [false, true] {
        let admission =
            buffered_admission(if size_limit { 5 } else { 4096 }, Duration::from_secs(1));
        let mut fixture = Fixture::new(true, StatusCode::OK, admission, true).await;
        let response = fixture.request(true, &[], "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.upstream_received().await;
        fixture.chunk(FIRST).await;
        if !size_limit {
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(30),
                    fixture.admission.delivery.notified()
                )
                .await
                .is_err()
            );
            fixture.chunk(LAST).await;
            fixture.finish_body();
        }
        notified(&fixture.admission.delivery).await;
        assert!(!response.is_finished(), "headers exposed before resume ACK");
        fixture.admission.resume_gate.add_permits(1);
        if size_limit {
            fixture.chunk(LAST).await;
            fixture.finish_body();
        }
        let response = response.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), format!("{FIRST}{LAST}"));
        assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn buffered_stream_timeout_or_external_wake_delivers_before_upstream_eof() {
    for external in [false, true] {
        let admission = buffered_admission(
            4096,
            if external {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(100)
            },
        );
        let mut fixture = Fixture::new(true, StatusCode::OK, admission, true).await;
        let response = fixture.request(true, &[], "test-model");
        notified(&fixture.admission.entered).await;
        fixture.admission.enter_gate.add_permits(1);
        fixture.upstream_received().await;
        // Even silence before the first byte cannot keep the prefix wait alive.
        if external {
            fixture.admission.wake.notify_one();
        }
        notified(&fixture.admission.delivery).await;
        assert!(!response.is_finished());
        fixture.admission.resume_gate.add_permits(1);
        let response = response.await.unwrap();
        fixture.chunk(FIRST).await;
        fixture.chunk(LAST).await;
        fixture.finish_body();
        assert_eq!(response.text().await.unwrap(), format!("{FIRST}{LAST}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_prefix_buffering_cancels_owned_wait_once() {
    let admission = buffered_admission(4096, Duration::from_secs(2));
    let mut fixture = Fixture::new(true, StatusCode::OK, admission, true).await;
    let response = fixture.request(true, &[], "test-model");
    notified(&fixture.admission.entered).await;
    fixture.admission.enter_gate.add_permits(1);
    fixture.upstream_received().await;
    fixture.chunk(FIRST).await;
    fixture.stop();
    notified(&fixture.admission.cancelled).await;
    assert!(response.await.unwrap().status().is_server_error());
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmarked_stream_has_multiple_resume_barriers_and_one_final_retirement() {
    let mut admission = buffered_admission(FIRST.len(), Duration::from_secs(2));
    admission.repeat_batches = true;
    let mut fixture = Fixture::new(true, StatusCode::OK, admission, true).await;
    let response = fixture.request(true, &[], "test-model");
    notified(&fixture.admission.entered).await;
    fixture.admission.enter_gate.add_permits(1);
    fixture.upstream_received().await;
    fixture.chunk(FIRST).await;
    notified(&fixture.admission.delivery).await;
    assert!(!response.is_finished());
    fixture.admission.resume_gate.add_permits(1);
    let response = response.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = tokio::spawn(async move { response.text().await.unwrap() });
    notified(&fixture.admission.drained).await;
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 0);
    fixture.chunk(LAST).await;
    fixture.finish_body();
    notified(&fixture.admission.delivery).await;
    assert!(!body.is_finished());
    fixture.admission.resume_gate.add_permits(1); // Second batch resume.
    notified(&fixture.admission.delivery).await; // EOF after final batch drain.
    assert_eq!(fixture.admission.batches.load(Ordering::SeqCst), 2);
    fixture.admission.resume_gate.add_permits(1);
    assert_eq!(body.await.unwrap(), format!("{FIRST}{LAST}"));
    assert_eq!(fixture.admission.entries.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.resumes.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.admission.cancellations.load(Ordering::SeqCst), 0);
}
