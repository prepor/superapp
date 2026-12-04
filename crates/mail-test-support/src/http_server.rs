//! Reusable mock HTTP/1.1 server running on a dedicated background OS thread + Tokio runtime.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::thread::JoinHandle;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn query_param(&self, key: &str) -> Option<String> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    }

    pub fn json_body(&self) -> Result<serde_json::Value, String> {
        serde_json::from_slice(&self.body).map_err(|e| format!("invalid JSON body: {e}"))
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(value).unwrap_or_default(),
        }
    }

    pub fn bytes(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            body,
        }
    }

    pub fn redirect(status: u16, location: &str) -> Self {
        Self {
            status,
            headers: vec![("location".into(), location.into())],
            body: Vec::new(),
        }
    }

    pub fn text(status: u16, text: &str) -> Self {
        Self::bytes(status, "text/plain; charset=utf-8", text.as_bytes().to_vec())
    }
}

pub struct MockHttpServer {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MockHttpServer {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("mail-mock-http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("mock http tokio runtime");
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind loopback mock server");
                    let addr = listener.local_addr().expect("mock local_addr");
                    let _ = addr_tx.send(addr);

                    loop {
                        tokio::select! {
                            _ = &mut shutdown_rx => break,
                            accepted = listener.accept() => {
                                let Ok((stream, _)) = accepted else { continue };
                                let h = Arc::clone(&handler);
                                tokio::spawn(async move {
                                    let io = TokioIo::new(stream);
                                    let svc = service_fn(move |req: Request<Incoming>| {
                                        let h = Arc::clone(&h);
                                        async move {
                                            let method = req.method().as_str().to_string();
                                            let path = req.uri().path().to_string();
                                            let query = req.uri().query().unwrap_or("").to_string();
                                            let mut headers = HashMap::new();
                                            for (k, v) in req.headers() {
                                                if let Ok(s) = v.to_str() {
                                                    headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                                                }
                                            }
                                            let body = req
                                                .into_body()
                                                .collect()
                                                .await
                                                .map(|c| c.to_bytes().to_vec())
                                                .unwrap_or_default();
                                            let http_req = HttpRequest {
                                                method,
                                                path,
                                                query,
                                                headers,
                                                body,
                                            };
                                            // Run handler on blocking pool so request barriers never stall the mock accept loop!
                                            let resp = tokio::task::spawn_blocking(move || h(http_req))
                                                .await
                                                .unwrap_or_else(|_| HttpResponse::text(500, "mock handler panicked"));
                                            let mut builder = Response::builder()
                                                .status(StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
                                            for (k, v) in resp.headers {
                                                builder = builder.header(k, v);
                                            }
                                            let built = builder
                                                .body(Full::new(Bytes::from(resp.body)))
                                                .unwrap();
                                            Ok::<_, hyper::Error>(built)
                                        }
                                    });
                                    let _ = http1::Builder::new()
                                        .keep_alive(true)
                                        .serve_connection(io, svc)
                                        .await;
                                });
                            }
                        }
                    }
                });
            })
            .expect("spawn mock http thread");

        let addr = addr_rx.recv().expect("mock http server failed to bind");
        Self {
            addr,
            shutdown_tx: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
