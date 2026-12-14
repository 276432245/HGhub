//! 回归：上游发完响应头和部分 body 后静默（连接不断开）时，
//! 媒体代理必须在空闲超时后结束响应，而不是无限挂起；并确保传输名额被释放。
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
    routing::any,
    Router,
};
use futures_util::{stream, StreamExt};
use hghub_hpp::PluginManager;
use serde_json::json;
use std::{sync::Arc, time::Duration};

const SIZE: usize = 1024 * 1024;
const PARTIAL: usize = 64 * 1024;

async fn fixture(_method: Method, headers: HeaderMap, uri: Uri) -> Response<Body> {
    let range = headers.get("range").and_then(|v| v.to_str().ok());
    let (start, end) = match range
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.split_once('-'))
    {
        Some((a, b)) if !a.is_empty() => (
            a.parse::<usize>().unwrap(),
            if b.is_empty() { SIZE - 1 } else { b.parse::<usize>().unwrap().min(SIZE - 1) },
        ),
        _ => (0, SIZE - 1),
    };
    let partial = range.is_some();
    let mut builder = Response::builder()
        .status(if partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header("content-type", "video/mp4")
        .header("accept-ranges", "bytes")
        .header("etag", "\"stall-v1\"")
        .header("content-length", end - start + 1);
    if partial {
        builder = builder.header("content-range", format!("bytes {start}-{end}/{SIZE}"));
    }
    if uri.path() == "/stall.mp4" {
        let first = Bytes::from(vec![0x5au8; PARTIAL]);
        let body = stream::once(async move { Ok::<_, std::io::Error>(first) }).chain(stream::once(async {
            std::future::pending::<Result<Bytes, std::io::Error>>().await
        }));
        return builder.body(Body::from_stream(body)).unwrap();
    }
    builder.body(Body::from(vec![0x5au8; end - start + 1])).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_upstream_is_aborted_by_idle_timeout() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/*path", any(fixture))).await.unwrap()
    });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    hghub_hpp::proxy::bind(dir.path());
    hghub_hpp::proxy::set("off", "").unwrap();

    let source = format!(r#"
export const meta={{id:'fixture.stall',name:'Stall',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{
  media:{{getDetail({{id}}){{return {{id,title:'Fixture',playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback({{mediaId}}){{return {{streams:[{{url:'{base}/'+(mediaId==='stall'?'stall.mp4':'ok.mp4'),format:'progressive'}}]}};}}}}
}});
"#);
    manager.import_code(source, None, false).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let prepare = |id: &'static str| {
        let manager = manager.clone();
        async move {
            manager
                .prepare_media(
                    "fixture.stall",
                    json!({"mediaId":id,"episodeId":"one","reason":"play","codecs":["h264"]}),
                    0,
                    None,
                    uuid::Uuid::new_v4().to_string(),
                )
                .await
                .unwrap()
        }
    };

    let ok = prepare("ok").await;
    let control = tokio::time::timeout(Duration::from_secs(10), async {
        client.get(&ok.url).header("range", "bytes=0-").send().await.unwrap().bytes().await.unwrap()
    })
    .await
    .expect("control response must complete");
    assert_eq!(control.len(), SIZE);

    let stall = prepare("stall").await;
    let (received, outcome) = tokio::time::timeout(Duration::from_secs(15), async {
        let response = client.get(&stall.url).header("range", "bytes=0-").send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        let mut received = 0usize;
        let mut body = response.bytes_stream();
        loop {
            match body.next().await {
                Some(Ok(chunk)) => received += chunk.len(),
                Some(Err(error)) => return (received, Err(error.to_string())),
                None => return (received, Ok(())),
            }
        }
    })
    .await
    .expect("idle timeout must abort the stalled response");
    assert!(received > 0, "bytes delivered before the stall must reach the player");
    assert!(outcome.is_err(), "stalled response must surface an error, not a clean EOF");
    println!("aborted after {received} bytes: {}", outcome.unwrap_err());

    // 占住其余五个名额，第六个请求必须在这些连接空闲超时前完成。
    let body = tokio::time::timeout(Duration::from_secs(3), async {
        let mut held = Vec::new();
        for _ in 0..5 {
            let mut response = client.get(&stall.url).header("range", "bytes=0-").send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
            assert!(response.chunk().await.unwrap().is_some());
            held.push(response);
        }
        client.get(&ok.url).header("range", "bytes=0-").send().await.unwrap().bytes().await.unwrap()
    })
    .await
    .expect("media transfer permit must be released after the abort");
    assert_eq!(body.len(), SIZE);
    server.abort();
}
