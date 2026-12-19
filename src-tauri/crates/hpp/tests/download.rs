use axum::{
    body::Body,
    http::{HeaderMap, Method, Response, StatusCode, Uri},
    routing::any,
    Router,
};
use hghub_hpp::{ipc, PluginManager};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

async fn upstream(method: Method, uri: Uri, headers: HeaderMap) -> Response<Body> {
    let path = uri.path();
    let data: Vec<u8> = match path {
        "/master.m3u8" => b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"zh\",DEFAULT=YES,URI=\"audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=1280x720,AUDIO=\"aud\"\nvideo.m3u8\n".to_vec(),
        "/video.m3u8" => b"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:10,\nv0.m4s\n#EXTINF:10,\nv1.m4s\n#EXT-X-ENDLIST\n".to_vec(),
        "/audio.m3u8" => b"#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\na0.ts\n#EXT-X-ENDLIST\n".to_vec(),
        "/plain.m3u8" => b"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n#EXT-X-BYTERANGE:5@0\nall.ts\n#EXT-X-BYTERANGE:6@5\nall.ts\n#EXT-X-ENDLIST\n".to_vec(),
        "/clear_master.m3u8" => b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"zh\",DEFAULT=YES,URI=\"clear_audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,AUDIO=\"aud\"\nclear_video.m3u8\n".to_vec(),
        "/clear_video.m3u8" => b"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:10,\nv0.m4s\n#EXTINF:10,\nv1.m4s\n#EXT-X-ENDLIST\n".to_vec(),
        "/clear_audio.m3u8" => b"#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\na0.ts\n#EXT-X-ENDLIST\n".to_vec(),
        "/movie.mp4" => (0..20000usize).map(|i| (i % 251) as u8).collect(),
        "/init.mp4" => b"INITDATA".to_vec(),
        "/key.bin" => b"0123456789abcdef".to_vec(),
        "/v0.m4s" => b"VIDEO0".to_vec(),
        "/v1.m4s" => b"VIDEO1".to_vec(),
        "/a0.ts" => b"AUDIO0".to_vec(),
        "/all.ts" => b"0123456789ABCDEF".to_vec(),
        _ => b"missing".to_vec(),
    };
    let content_type = if path.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if matches!(path, "/movie.mp4" | "/init.mp4") {
        "video/mp4"
    } else if matches!(path, "/a0.ts" | "/all.ts") {
        "video/mp2t"
    } else {
        "application/octet-stream"
    };
    let range = headers
        .get("range")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let size = data.len();
    let mut builder = Response::builder()
        .header("content-type", content_type)
        .header("accept-ranges", "bytes");
    let (start, end, status) = if let Some(raw) = range.strip_prefix("bytes=") {
        let (start, end) = raw.split_once('-').unwrap();
        let start: usize = if start.is_empty() {
            size - end.parse::<usize>().unwrap()
        } else {
            start.parse().unwrap()
        };
        let end: usize = if end.is_empty() {
            size - 1
        } else {
            end.parse::<usize>().unwrap().min(size - 1)
        };
        builder = builder.header("content-range", format!("bytes {start}-{end}/{size}"));
        (start, end, StatusCode::PARTIAL_CONTENT)
    } else {
        (0, size - 1, StatusCode::OK)
    };
    builder
        .status(status)
        .header("content-length", end - start + 1)
        .body(if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(data[start..=end].to_vec())
        })
        .unwrap()
}

async fn start_download(manager: &Arc<PluginManager>, media_id: &str) -> Value {
    ipc::dispatch(
        manager,
        "download.start".into(),
        json!({
            "id": "fixture.download",
            "args": {"mediaId": media_id, "episodeId": "e1", "playlistId": "main", "reason": "play"},
            "title": format!("Title {media_id}"),
            "episodeLabel": "第 1 集",
        }),
    )
    .await
    .unwrap()
}

async fn wait_done(manager: &Arc<PluginManager>, id: &str) -> Value {
    for _ in 0..600 {
        let list = ipc::dispatch(manager, "download.list".into(), json!({}))
            .await
            .unwrap();
        if let Some(item) = list.as_array().unwrap().iter().find(|item| item["id"] == id) {
            match item["status"].as_str().unwrap() {
                "done" => return item.clone(),
                "failed" | "canceled" => panic!("download failed: {item}"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("download {id} did not finish");
}

fn uri_attributes(text: &str) -> Vec<String> {
    text.match_indices("URI=\"")
        .map(|(index, _)| {
            let rest = &text[index + 5..];
            rest[..rest.find('"').unwrap()].to_string()
        })
        .collect()
}

#[tokio::test]
async fn downloads_hls_and_progressive_through_loopback_proxy() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/*path", any(upstream));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
export const meta={{id:'fixture.download',name:'Download',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{
  media:{{
    getDetail({{id}}){{return {{id,title:'Fixture',playlists:[{{id:'main',episodes:[{{id:'e1',index:1}}]}}]}};}},
    resolvePlayback({{mediaId}}){{return {{streams:[{{url:'{base}/'+(mediaId==='hls'?'master.m3u8':mediaId==='plain'?'plain.m3u8':mediaId==='clear'?'clear_master.m3u8':'movie.mp4'),format:mediaId==='movie'?'progressive':'hls'}}]}};}}
  }}
}});
"#
    );
    assert_eq!(manager.import_code(source, None, false).await.unwrap().status, "ready");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let hls = start_download(&manager, "hls").await;
    let hls_id = hls["id"].as_str().unwrap().to_string();
    let done = wait_done(&manager, &hls_id).await;
    assert_eq!(done["format"], "hls");
    assert_eq!(done["kind"], "hls");
    assert_eq!(done["file"], "index.m3u8");
    let url = done["url"].as_str().unwrap().to_string();
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    let index = response.text().await.unwrap();
    assert!(index.contains("video.m3u8") && index.contains("audio.m3u8"));
    let download_dir = url.rsplit_once('/').unwrap().0.to_string();

    let video = client
        .get(format!("{download_dir}/video.m3u8"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(video.contains("#EXT-X-ENDLIST"));
    let uris = uri_attributes(&video);
    assert_eq!(uris.len(), 2);
    let init = client
        .get(format!("{download_dir}/{}", uris[0]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&init[..], b"INITDATA");
    let key = client
        .get(format!("{download_dir}/{}", uris[1]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&key[..], b"0123456789abcdef");
    let video_segments: Vec<String> = video
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(String::from)
        .collect();
    assert_eq!(video_segments.len(), 2);
    let first = client
        .get(format!("{download_dir}/{}", video_segments[0]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&first[..], b"VIDEO0");
    let second = client
        .get(format!("{download_dir}/{}", video_segments[1]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&second[..], b"VIDEO1");
    let audio = client
        .get(format!("{download_dir}/audio.m3u8"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let audio_segment = audio
        .lines()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let audio_bytes = client
        .get(format!("{download_dir}/{audio_segment}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&audio_bytes[..], b"AUDIO0");

    let plain = start_download(&manager, "plain").await;
    let plain_id = plain["id"].as_str().unwrap().to_string();
    let done = wait_done(&manager, &plain_id).await;
    let plain_url = done["url"].as_str().unwrap().to_string();
    let plain_dir = plain_url.rsplit_once('/').unwrap().0.to_string();
    let plain_index = client.get(&plain_url).send().await.unwrap().text().await.unwrap();
    assert!(!plain_index.contains("BYTERANGE"));
    let plain_segments: Vec<String> = plain_index
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(String::from)
        .collect();
    assert_eq!(plain_segments.len(), 2);
    let part0 = client
        .get(format!("{plain_dir}/{}", plain_segments[0]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&part0[..], b"01234");
    let part1 = client
        .get(format!("{plain_dir}/{}", plain_segments[1]))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&part1[..], b"56789A");

    let movie = start_download(&manager, "movie").await;
    let movie_id = movie["id"].as_str().unwrap().to_string();
    let done = wait_done(&manager, &movie_id).await;
    assert_eq!(done["format"], "progressive");
    assert_eq!(done["kind"], "file");
    let movie_url = done["url"].as_str().unwrap().to_string();
    let full = client.get(&movie_url).send().await.unwrap();
    assert_eq!(full.status(), 200);
    assert_eq!(full.headers()["access-control-allow-origin"], "*");
    let bytes = full.bytes().await.unwrap();
    let expected: Vec<u8> = (0..20000usize).map(|i| (i % 251) as u8).collect();
    assert_eq!(&bytes[..], &expected[..]);
    let partial = client
        .get(&movie_url)
        .header("range", "bytes=0-3")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), 206);
    assert_eq!(partial.headers()["content-range"], "bytes 0-3/20000");
    assert_eq!(&partial.bytes().await.unwrap()[..], &expected[..4]);

    assert_eq!(done["status"], "done");
    let direct_export =
        hghub_hpp::download::prepare_gallery_export(&dir.path().join("downloads"), &movie_id).unwrap();
    assert!(direct_export.direct);
    assert_eq!(direct_export.mime, "video/mp4");
    assert_eq!(direct_export.audio_path, None);
    assert!(direct_export.title.contains("Title movie"));
    assert!(direct_export.video_path.ends_with("video.mp4"));
    assert!(std::path::Path::new(&direct_export.video_path).is_file());

    let clear = start_download(&manager, "clear").await;
    let clear_id = clear["id"].as_str().unwrap().to_string();
    let clear_done = wait_done(&manager, &clear_id).await;
    assert_eq!(clear_done["status"], "done");
    let clear_export =
        hghub_hpp::download::prepare_gallery_export(&dir.path().join("downloads"), &clear_id).unwrap();
    assert!(!clear_export.direct);
    assert!(clear_export.video_path.ends_with("video.mp4"));
    assert_eq!(std::fs::read(&clear_export.video_path).unwrap(), b"INITDATAVIDEO0VIDEO1");
    let audio_path = clear_export.audio_path.expect("audio track exported");
    assert!(audio_path.ends_with("audio.ts"));
    assert_eq!(std::fs::read(audio_path).unwrap(), b"AUDIO0");

    ipc::dispatch(
        &manager,
        "download.remove".into(),
        json!({"id": movie_id}),
    )
    .await
    .unwrap();
    let missing = client.get(&movie_url).send().await.unwrap();
    assert_eq!(missing.status(), 404);

    server.abort();
}
