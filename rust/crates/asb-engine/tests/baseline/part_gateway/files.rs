//! The file uploads of the phones. The members have theirs in `peers.rs`.

use asb_core::phone_files::MAX_FILE_BYTES;

use super::*;

async fn with_messages() -> (Fixture, String, String) {
    let f = fixture(Setup::default()).await;
    f.save(json!({ "message": true })).await.unwrap();
    let (id, token) = f.pair("Phone A").await;
    (f, id, token)
}

fn head(token: &str, name: &str, rest: &str) -> String {
    format!(
        "POST /phone/v1/files HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\nX-ASB-File-Name: {name}\r\n{rest}\r\n\r\n"
    )
}

async fn upload(f: &Fixture, token: &str, name: &str, data: Vec<u8>) -> Got {
    let headers = vec![("x-asb-file-name", name.to_owned()), ("content-type", "x-custom/ignored".into())];
    f.ask(
        "/phone/v1/files",
        Ask { method: Some("POST"), token: Some(token), body: Some(data), headers, ..Ask::default() },
    )
    .await
}

/// Starts `count` uploads whose bodies stay open (up to 4 concurrent per device), waiting until a 5th gets 409.
async fn fill_uploads(f: &Fixture, token: &str) -> Vec<Socket> {
    let mut open = Vec::new();
    for index in 0..4 {
        let mut socket = f.socket().await;
        socket.write(head(token, &format!("part-{index}.png"), "Content-Length: 2000") + "1234").await;
        open.push(socket);
    }
    until("four open uploads", async || {
        let mut fifth = f.socket().await;
        fifth.write(head(token, "fifth.png", "Content-Length: 5000000")).await;
        // The other answer comes only with the body, so this one ends its connection.
        let reply = tokio::time::timeout(Duration::from_millis(200), fifth.reply()).await;
        reply.is_ok_and(|reply| reply.is_some_and(|reply| reply.starts_with("HTTP/1.1 409 ")))
    })
    .await;
    open
}

#[test]
fn gateway_allows_4_concurrent_uploads_rejects_a_5th_with_409_allows_another_device_and_clears_the_mark() {
    local(async {
        let (f, _, token) = with_messages().await;
        let other = f.pair("Phone B").await.1;
        let mut open = fill_uploads(&f, &token).await;
        let mut fifth = f.socket().await;
        fifth.write(head(&token, "fifth.png", "Content-Length: 5000000")).await;
        let reply = fifth.rest().await;
        assert!(
            reply.starts_with("HTTP/1.1 409 ") && reply.contains(r#"{"error":"A file is being sent."}"#),
            "{reply}"
        );
        assert!(reply.to_ascii_lowercase().contains("connection: close"));
        // Phone B is not blocked while Phone A holds all 4 upload slots.
        assert_eq!(upload(&f, &other, "other.png", vec![1; 9]).await.status, 200);
        // Finishing all 4 concurrent uploads succeeds and frees the slots.
        for socket in &mut open {
            socket.write(vec![b'x'; 1996]).await;
            let reply = socket.reply().await.unwrap();
            assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
        }
        drop(open);
        until("the end of the uploads", async || upload(&f, &token, "after.png", vec![1; 9]).await.status == 200).await;
    });
}

#[test]
fn revoking_a_phone_stops_an_upload_that_already_passed_authorization() {
    local(async {
        let (f, id, token) = with_messages().await;
        let mut open = fill_uploads(&f, &token).await;
        f.gateway.revoke_device(&id).await.unwrap();
        open[0].write(vec![b'x'; 1996]).await;
        let reply = open[0].reply().await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 401 "), "{reply}");
        assert!(reply.contains(r#"{"error":"This phone is not paired with ASB."}"#));
        assert!(f.seen().is_empty());
    });
}

#[test]
fn upload_cut_at_9_mib_leaves_no_file_10_mib_and_1_byte_gives_413_false_content_length_fails_cleanly() {
    local(async {
        let (f, _, token) = with_messages().await;
        let cut = |declared: usize, sent: usize| {
            let (f, token) = (&f, &token);
            async move {
                let mut socket = f.socket().await;
                socket.write(head(token, "big.png", &format!("Content-Length: {declared}"))).await;
                socket.write(vec![b'X'; sent]).await;
            }
        };
        // The next upload shows that the one before has its mark no longer.
        let ended = async || {
            until("the end of the upload", async || upload(&f, &token, "a.txt", b"ok".to_vec()).await.status == 200)
                .await;
        };
        cut(9 * 1024 * 1024 + 4096, 9 * 1024 * 1024).await;
        ended().await;
        cut(10_000, 100).await;
        ended().await;
        // 10 MiB + 1 byte with Content-Length: 413 at once, and the connection ends.
        let mut over = f.socket().await;
        over.write(head(&token, "over.png", &format!("Content-Length: {}", MAX_FILE_BYTES + 1))).await;
        let reply = over.rest().await;
        assert!(reply.starts_with("HTTP/1.1 413 ") && reply.contains("The file is too large."), "{reply}");
        // 10 MiB + 1 byte chunked: 413 too.
        let mut chunked = f.socket().await;
        chunked.write(head(&token, "chunked.png", "Transfer-Encoding: chunked")).await;
        let part = [b"100000\r\n".to_vec(), vec![b'a'; 1024 * 1024], b"\r\n".to_vec()].concat();
        for _ in 0..10 {
            chunked.write(&part).await;
        }
        chunked.write("1\r\nZ\r\n0\r\n\r\n").await;
        assert!(chunked.rest().await.starts_with("HTTP/1.1 413 "));
        // A header above 1024 bytes is refused by the gateway before the proxy.
        assert_eq!(upload(&f, &token, &"%61".repeat(350), b"ok".to_vec()).await.both(), error(400, "Invalid file."));
        assert_eq!(upload(&f, &token, "a.txt", Vec::new()).await.both(), error(400, "Invalid file."));
        ended().await;
        assert_eq!(f.seen().len(), 3);
    });
}

#[test]
fn a_10_mib_upload_goes_through_the_gateway_to_api_files_and_is_kept_whole() {
    local(async {
        let (f, id, token) = with_messages().await;
        assert_eq!(upload(&f, &token, "caf%C3%A9.bin", vec![0x5a; MAX_FILE_BYTES]).await.status, 200);
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.method, &*seen.url, seen.body.len()), ("POST", "/api/files", MAX_FILE_BYTES));
        assert!(seen.body.iter().all(|byte| *byte == 0x5a));
        assert_eq!(seen.header("content-type"), Some("application/octet-stream"));
        assert_eq!(seen.header("content-length"), Some("10485760"));
        assert_eq!(seen.header("x-asb-file-name"), Some("caf%C3%A9.bin"));
        assert_eq!(seen.header("x-asb-phone-device-id"), Some(&*id));
    });
}

#[test]
fn upload_gates_and_hello_files_flag() {
    local(async {
        let f = fixture(Setup::default()).await;
        f.save(json!({ "sendText": true, "message": false })).await.unwrap();
        let token = f.pair("Pixel").await.1;
        // With message switch off: hello files is false, upload route is 404.
        assert_eq!(f.hello(&token).await["files"], json!(false));
        assert_eq!(upload(&f, &token, "a.png", vec![1]).await.both(), no_route());
        assert_eq!(f.post("/peer/v1/files", &token, "").await.both(), no_route());
        // With just the message switch on, hello files is true and the upload route works.
        f.save(json!({ "sendText": false, "message": true })).await.unwrap();
        assert_eq!(f.hello(&token).await["files"], json!(true));
        assert_eq!(f.get("/phone/v1/files", &token).await.status, 405);
        let ask = Ask { method: Some("POST"), body: Some(vec![1]), ..Ask::default() };
        assert_eq!(f.ask("/phone/v1/files", ask).await.status, 401);
        assert_eq!(upload(&f, &token, "a.png", vec![1]).await.status, 200);
        assert_eq!(f.post_json("/phone/v1/files/delete", &token, json!({})).await.status, 404);
        assert_eq!(f.seen_urls(), ["/api/files"]);
    });
}
