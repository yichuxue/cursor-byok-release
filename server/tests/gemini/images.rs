use std::io::Cursor;

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{ImageFormat, RgbImage};

use super::*;

fn encoded(format: ImageFormat) -> String {
    let mut buffer = Cursor::new(Vec::new());
    RgbImage::new(2, 1).write_to(&mut buffer, format).unwrap();
    STANDARD.encode(buffer.into_inner())
}

pub(super) fn png_with_metadata() -> String {
    let mut data = STANDARD.decode(encoded(ImageFormat::Png)).unwrap();
    let end = data.split_off(data.len() - 12);
    let mut crc = flate2::Crc::new();
    crc.update(b"byOk");
    crc.update(&end);
    data.extend(12u32.to_be_bytes());
    data.extend(b"byOk");
    data.extend(&end);
    data.extend(crc.sum().to_be_bytes());
    data.extend(end);
    STANDARD.encode(data)
}

pub(super) fn jpeg_with_thumbnail() -> String {
    let thumbnail = STANDARD.decode(encoded(ImageFormat::Jpeg)).unwrap();
    let mut data = thumbnail.clone();
    let jfif_length = u16::from_be_bytes([data[4], data[5]]);
    let tail = data.split_off(4 + usize::from(jfif_length));
    data.extend([0xff, 0xe0]);
    data.extend(u16::try_from(8 + thumbnail.len()).unwrap().to_be_bytes());
    data.extend(b"JFXX\0\x10");
    data.extend(thumbnail);
    data.extend(tail);
    STANDARD.encode(data)
}

fn image(path: &str, mime: &str, data: &str) -> Value {
    let url = format!("data:{mime};base64,{data}");
    match path {
        "chat/completions" => json!({"type":"image_url","image_url":{"url":url}}),
        "responses" => json!({"type":"input_image","image_url":url}),
        "messages" => {
            json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}})
        }
        _ => unreachable!(),
    }
}

fn input(path: &str, history: Value, stream: bool) -> Value {
    let mut body = json!({"model":"google/gemini-test","stream":stream});
    if path == "responses" {
        body["input"] = history;
    } else {
        body["messages"] = history;
        if path == "messages" {
            body["max_tokens"] = json!(100);
        }
    }
    body
}

#[tokio::test]
async fn six_external_entries_preserve_image_bytes_order_and_history() {
    let reply = Reply::stream(frame(json!({
        "candidates":[{"content":{"parts":[{"text":"Gemini"}]},"finishReason":"STOP"}]
    })));
    let (base, received, server) = script(vec![reply; 6]).await;
    let (router, store, _directory) = gateway(&base).await;
    let png = encoded(ImageFormat::Png);
    let jpeg = encoded(ImageFormat::Jpeg);
    let webp = encoded(ImageFormat::WebP);
    for path in ["chat/completions", "responses", "messages"] {
        let text = if path == "responses" {
            "input_text"
        } else {
            "text"
        };
        let history = json!([
            {"role":"user","content":[
                {"type":text,"text":"first"},
                image(path, "image/png", &png),
                {"type":text,"text":"second"},
                image(path, "image/webp", &webp)
            ]},
            {"role":"assistant","content":"answer"},
            {"role":"user","content":[image(path, "image/jpeg", &jpeg)]}
        ]);
        for stream in [false, true] {
            let body = input(path, history.clone(), stream);
            let (status, reply) = send(router.clone(), &format!("/byok/v1/{path}"), body).await;
            assert_eq!(status, StatusCode::OK, "{path} stream={stream}: {reply}");
            assert!(reply.contains("Gemini"));
        }
    }
    let requests = received.lock().await;
    assert_eq!(requests.len(), 6);
    for (_, _, body) in requests.iter() {
        assert_eq!(
            body["contents"],
            json!([
                {"role":"user","parts":[
                    {"text":"first"},
                    {"inlineData":{"mimeType":"image/png","data":png}},
                    {"text":"second"},
                    {"inlineData":{"mimeType":"image/webp","data":webp}}
                ]},
                {"role":"model","parts":[{"text":"answer"}]},
                {"role":"user","parts":[{"inlineData":{"mimeType":"image/jpeg","data":jpeg}}]}
            ])
        );
    }
    drop(requests);
    assert_eq!(store.llm_calls(100).await.unwrap().len(), 6);
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn invalid_images_fail_before_stream_headers_call_or_upstream() {
    const GIF_1X1: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

    let (base, received, server) = script(Vec::new()).await;
    let (router, store, _directory) = gateway(&base).await;
    let png = encoded(ImageFormat::Png);
    let gif = STANDARD.encode(GIF_1X1);
    let url = format!("data:image/png;base64,{png}");
    for path in ["chat/completions", "responses", "messages"] {
        let valid = image(path, "image/png", &png);
        let mut invalid = vec![
            image(path, "image/png", ""),
            image(path, "image/png", "not-base64"),
            image(path, "image/png", "iVBORw0KGgo="),
            image(path, "image/jpeg", &png),
            image(path, "image/gif", &gif),
            image(path, "image/png;charset=utf-8", &png),
            image(path, "text/plain", &png),
        ];
        match path {
            "chat/completions" => invalid.extend([
                json!({"type":"image_url","image_url":{"url":"https://invalid.invalid/image"}}),
                json!({"type":"image_url","image_url":{"url":url,"detail":"high"}}),
                json!({"type":"image_url","image_url":url}),
                image("responses", "image/png", &png),
            ]),
            "responses" => invalid.extend([
                json!({"type":"input_image","image_url":"file:///private/image"}),
                json!({"type":"input_image","file_id":"local"}),
                json!({"type":"input_image","image_url":url,"detail":"auto"}),
                json!({"type":"input_image","image_url":{"url":url}}),
                image("messages", "image/png", &png),
            ]),
            "messages" => invalid.extend([
                json!({"type":"image","source":{"type":"url","url":"https://invalid.invalid/image"}}),
                json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":png,"file_id":"local"}}),
                json!({"type":"image","source":{"media_type":"image/png","data":png}}),
                image(path, "image/png", &url),
                image("chat/completions", "image/png", &png),
            ]),
            _ => unreachable!(),
        }
        let mut histories = vec![
            json!([{"role":"assistant","content":[valid]}]),
            json!([{"role":"system","content":[valid]},{"role":"user","content":"ask"}]),
            json!([{"content":[valid]}]),
            json!([{"role":"user","content":vec![valid.clone(); 16]}, {"role":"user","content":[valid]}]),
        ];
        histories.extend(
            invalid
                .into_iter()
                .map(|part| json!([{"role":"user","content":[valid,part]}])),
        );
        for (case, history) in histories.iter().enumerate() {
            for stream in [false, true] {
                let body = input(path, history.clone(), stream);
                let (status, detail) =
                    send(router.clone(), &format!("/byok/v1/{path}"), body).await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "{path} case={case} stream={stream}"
                );
                assert!(!detail.contains(&png));
            }
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(100).await.unwrap().is_empty());
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn concatenated_images_are_not_forwarded_as_single_attachments() {
    let (base, received, server) = script(Vec::new()).await;
    let (router, store, _directory) = gateway(&base).await;
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
        let data = STANDARD.decode(encoded(format)).unwrap();
        let joined = STANDARD.encode(data.repeat(2));
        for path in ["chat/completions", "responses", "messages"] {
            let part = image(path, format.to_mime_type(), &joined);
            for stream in [true, false] {
                let body = input(path, json!([{"role":"user","content":[part]}]), stream);
                let (status, detail) =
                    send(router.clone(), &format!("/byok/v1/{path}"), body).await;
                assert!(!detail.contains(&joined));
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "{format:?} {path} {stream}"
                );
            }
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(100).await.unwrap().is_empty());
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn total_bytes_are_checked_across_messages_before_decoding() {
    let (base, received, server) = script(Vec::new()).await;
    let (router, store, _directory) = gateway(&base).await;
    let image = image("responses", "image/png", &STANDARD.encode(vec![0; 524_289]));
    let body = input(
        "responses",
        json!([
            {"role":"user","content":[image]},
            {"role":"user","content":[image]}
        ]),
        true,
    );
    let (status, detail) = send(router, "/byok/v1/responses", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(detail.contains("1 MiB"));
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(100).await.unwrap().is_empty());
    server.abort();
    store.close().await;
}
