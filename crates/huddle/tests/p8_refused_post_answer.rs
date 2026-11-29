mod e2e_support;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::thread;
use std::time::Duration;

/// Larger than both loopback socket buffers, so the client is still writing the body when the
/// server closes.
const BODY_BYTES: usize = 8 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(10);

/// A server that refuses on the headers the way the router does: it reads the head only, sends a
/// whole 403, and closes with the body unread, which resets the connection under the client.
fn refuse_on_the_head(listener: TcpListener) {
    let (mut stream, _) = listener.accept().expect("accept");
    stream.set_read_timeout(Some(WAIT)).expect("read timeout");
    let mut head = Vec::new();
    let mut chunk = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).expect("read the head");
        assert!(read > 0, "the client sent a whole head");
        head.extend_from_slice(&chunk[..read]);
    }
    let answer = "HTTP/1.1 403 Forbidden\r\ncontent-length: 7\r\nconnection: close\r\n\r\nrefused";
    stream
        .write_all(answer.as_bytes())
        .expect("write the answer");
    stream.flush().expect("flush");
    let _ = stream.shutdown(Shutdown::Write);
}

#[test]
fn p8_a_post_refused_on_its_head_still_returns_the_answer_sent_before_the_reset() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = thread::spawn(move || refuse_on_the_head(listener));

    let body = vec![b'x'; BODY_BYTES];
    let reply = e2e_support::try_request(port, "POST", "/refused", &[], &body);
    server.join().expect("server thread");

    let reply = reply.expect("the answer sent before the reset is returned");
    assert_eq!(reply.status, 403);
    assert_eq!(reply.body, "refused");
}

#[test]
fn p8_a_connection_closed_before_any_answer_returns_none() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        drop(stream);
    });

    let reply = e2e_support::try_request(port, "POST", "/closed", &[], &vec![b'x'; BODY_BYTES]);
    server.join().expect("server thread");

    assert!(reply.is_none(), "no answer was sent: {reply:?}");
}
