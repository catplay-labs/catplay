use super::*;
use crate::rtsp_frame::{HttpStatus, RtspMethod, RtspQueue, RtspRequest, RtspResponse};
use catplay_iap2_client::{CsmRemote, CsmSessionCallbacks};
use catplay_util::{AsyncShutdown, EventReconciler, EventSleeper};
use futures::FutureExt;
use std::{net::SocketAddr, time::Duration};
use tokio::net::TcpStream;
async fn drive(client: &mut AsyncClient) {
    for _ in 0..16 {
        EventReconciler::reconcile(client).await.unwrap();
        if !matches!(client.sleep().now_or_never(), Some(Some(_))) {
            break;
        }
    }
}
fn client_fixture() -> (AsyncClient, AsyncClientDrain) {
    AsyncClient::new(false, CsmRemote::airplay(), Box::new(CsmSessionCallbacks::noop()))
}
#[tokio::test]
async fn legacy_input_opens_output_but_selected_type130_still_waits_for_data_peer() {
    let (mut client, drain) = client_fixture();
    drive(&mut client).await;
    let mut output = IapOutput::new(drain);
    assert!(output.take_bytes().is_none());
    output.legacy_input();
    assert!(output.sleep().await.is_some());
    assert!(output.take_bytes().is_some());

    let (mut client, drain) = client_fixture();
    drive(&mut client).await;
    let mut output = IapOutput::new(drain);
    output.select_data();
    output.legacy_input();
    assert!(output.take_bytes().is_none());
    output.connected();
    assert!(output.sleep().await.is_some());
    assert!(output.take_bytes().is_some());
}

#[tokio::test(start_paused = true)]
async fn output_keeps_one_inflight_command_and_propagates_response_or_timeout() {
    for response in [HttpStatus::Ok, HttpStatus::BadRequest] {
        let (queue, mut drain) = RtspQueue::fifo();
        let (mut client, mut iap_drain) = client_fixture();
        drive(&mut client).await;
        iap_drain.sleep().await;
        let mut output = IapOutput::new(iap_drain);
        output.legacy_input();
        let future = queue.request_timeout(RtspRequest::new(RtspMethod::Post, "/command"), Duration::from_secs(1));
        output.start_command(future);
        assert_eq!(queue.size(), 1);
        assert!(output.take_bytes().is_none());
        drain.drain();
        drain.feed(RtspResponse::new(None, response));
        assert!(output.sleep().await.is_some());
        let result = output.finish_command();
        assert_eq!(result.is_ok(), response == HttpStatus::Ok);
        if result.is_ok() {
            assert!(output.take_bytes().is_some(), "queued output resumes after the in-flight response");
        }
    }
    let (queue, _drain) = RtspQueue::fifo();
    let mut output = IapOutput::default();
    output.start_command(queue.request_timeout(RtspRequest::new(RtspMethod::Post, "/command"), Duration::from_secs(1)));
    assert!(output.sleep().await.is_some());
    assert!(matches!(output.finish_command(), Err(RtspError::Timeout)));
}

#[tokio::test]
async fn setup_rollback_closes_new_tunnel_and_allows_immediate_retry() {
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let (tunnel, port) = RcsTunnel::bind(bind, bind.ip(), [9; 32]).await.unwrap();
    let mut slot = Some(tunnel);
    rollback_new(false, &mut slot).await;
    assert!(slot.is_none());
    let retry_bind = SocketAddr::new(bind.ip(), port);
    let (mut retry, retry_port) = RcsTunnel::bind(retry_bind, bind.ip(), [10; 32])
        .await
        .unwrap();
    assert_eq!(retry_port, port);
    retry.shutdown().await;
}

#[tokio::test]
async fn setup_rollback_preserves_previously_established_tunnel() {
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let (tunnel, port) = RcsTunnel::bind(bind, bind.ip(), [9; 32]).await.unwrap();
    let mut slot = Some(tunnel);
    rollback_new(true, &mut slot).await;
    let socket = TcpStream::connect(SocketAddr::new(bind.ip(), port))
        .await
        .unwrap();
    assert!(slot.is_some());
    drop(socket);
    slot.as_mut().unwrap().shutdown().await;
}
