use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

use tokio::{
    io::AsyncWriteExt,
    net::{TcpStream, UnixStream},
};

use crate::support::{get, process::recover, server::TestServer, soon};

#[tokio::test]
async fn the_server_tells_the_time_of_the_clock_it_was_given() {
    let server = TestServer::start().await;
    let up = get(server.url("/up")).await;
    assert_eq!(up.status(), 200);
    assert_eq!(up.headers()["date"], "Tue, 01 Jan 2030 00:00:00 GMT");

    server.clock.advance(Duration::from_secs(36 * 60 * 60));
    let up = get(server.url("/up")).await;
    assert_eq!(up.headers()["date"], "Wed, 02 Jan 2030 12:00:00 GMT");
}

#[tokio::test]
async fn an_unfinished_request_holds_up_a_stop_for_five_seconds_only() {
    let server = TestServer::start().await;
    let clock = server.clock.clone();
    let mut unfinished = TcpStream::connect(server.address()).await.unwrap();
    unfinished.write_all(b"GET /up HTTP/1.1\r\n").await.unwrap();
    // Answered on a later connection, so the server has taken the unfinished one.
    get(server.url("/up")).await;

    let stopping = tokio::spawn(server.stop());
    let gives_up_at = soon(clock.next_deadline()).await;
    assert_eq!(gives_up_at.to_string(), "2030-01-01T00:00:05Z");
    clock.advance(Duration::from_millis(4_999));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!stopping.is_finished());

    clock.advance(Duration::from_millis(1));
    stopping.await.unwrap();
}

#[tokio::test]
async fn an_unfinished_command_holds_up_a_stop_for_five_seconds_only() {
    let server = TestServer::start().await;
    let clock = server.clock.clone();
    let socket = server.data_dir().join("socket");
    let mut unfinished = UnixStream::connect(&socket).await.unwrap();
    unfinished.write_all(b"{").await.unwrap();
    // Answered on a later connection, so the server has taken the unfinished one.
    let nobody = recover(server.data_dir(), "nobody@example.com").await;
    assert_eq!(nobody.status.code(), Some(1));

    let stopping = tokio::spawn(server.stop());
    soon(clock.next_deadline()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!stopping.is_finished());
    // No more are taken.
    assert!(UnixStream::connect(&socket).await.is_err());
    clock.advance(Duration::from_secs(5));
    soon(stopping).await.unwrap();
}

#[tokio::test]
async fn only_the_user_warder_runs_as_can_read_its_files() {
    let server = TestServer::start().await;
    let mut files = 0;
    for entry in fs::read_dir(server.data_dir()).unwrap() {
        let entry = entry.unwrap();
        let mode = entry.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{:?} is {mode:o}", entry.path());
        files += 1;
    }
    assert!(files > 0);
}

#[tokio::test]
async fn an_idle_server_waits_for_no_time_to_come() {
    let server = TestServer::start().await;
    get(server.url("/up")).await;
    // Time for background work to start, if there is any.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.clock.deadlines(), []);
}

#[tokio::test]
async fn a_server_that_was_down_for_a_day_starts_again_on_its_directory() {
    let stopped = TestServer::start().await.stop().await;
    stopped.clock.advance(Duration::from_secs(24 * 60 * 60));

    let server = stopped.start().await;
    let up = get(server.url("/up")).await;
    assert_eq!(up.status(), 200);
    assert_eq!(up.headers()["date"], "Wed, 02 Jan 2030 00:00:00 GMT");
}
