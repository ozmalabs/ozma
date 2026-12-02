//! Isolated WebRTC DataChannel transport experiment for controller service RPC.
//!
//! This package deliberately has its own Cargo workspace and lockfile. Its
//! local-only test demonstrates framing over a loopback DataChannel; it is not
//! a Connect adapter or a remote-access implementation.

#[path = "../../ozma-client/src/service_rpc.rs"]
pub mod service_rpc;

pub mod dispatch;

#[path = "../../ozma-client/src/service_channel_crypto.rs"]
pub mod service_channel_crypto;

#[cfg(test)]
mod tests {
    use std::{net::IpAddr, sync::Arc, time::Duration};

    use bytes::Bytes;
    use tokio::{sync::oneshot, time::timeout};
    use webrtc::{
        api::{media_engine::MediaEngine, setting_engine::SettingEngine, APIBuilder},
        data_channel::RTCDataChannel,
        ice_transport::ice_server::RTCIceServer,
        peer_connection::{configuration::RTCConfiguration, RTCPeerConnection},
    };

    use crate::service_rpc::{
        ServiceRpcControllerSummary, ServiceRpcErrorCode, ServiceRpcErrorResponse, ServiceRpcReply,
        ServiceRpcRequest, ServiceRpcResponse, MAX_SERVICE_RPC_REQUEST_BYTES,
        MAX_SERVICE_RPC_RESPONSE_BYTES, SERVICE_RPC_CONTRACT_VERSION,
    };

    const TEST_TIMEOUT: Duration = Duration::from_secs(10);

    async fn local_peer() -> Arc<RTCPeerConnection> {
        let mut settings = SettingEngine::default();
        settings.set_ip_filter(Box::new(is_local_candidate_ip));
        let api = APIBuilder::new()
            .with_media_engine(MediaEngine::default())
            .with_setting_engine(settings)
            .build();
        Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers: Vec::<RTCIceServer>::new(),
                ..Default::default()
            })
            .await
            .expect("create local-only peer connection"),
        )
    }

    async fn exchange_local_sdp(
        offerer: &Arc<RTCPeerConnection>,
        answerer: &Arc<RTCPeerConnection>,
    ) {
        let offer = offerer.create_offer(None).await.expect("create offer");
        let mut gathered = offerer.gathering_complete_promise().await;
        offerer
            .set_local_description(offer)
            .await
            .expect("set local offer");
        timeout(TEST_TIMEOUT, gathered.recv())
            .await
            .expect("offer ICE gathering timeout");
        let offer_sdp = offerer
            .local_description()
            .await
            .expect("local offer exists");
        assert_local_candidates(&offer_sdp.sdp);
        answerer
            .set_remote_description(offer_sdp)
            .await
            .expect("set remote offer");

        let answer = answerer.create_answer(None).await.expect("create answer");
        let mut gathered = answerer.gathering_complete_promise().await;
        answerer
            .set_local_description(answer)
            .await
            .expect("set local answer");
        timeout(TEST_TIMEOUT, gathered.recv())
            .await
            .expect("answer ICE gathering timeout");
        let answer_sdp = answerer
            .local_description()
            .await
            .expect("local answer exists");
        assert_local_candidates(&answer_sdp.sdp);
        offerer
            .set_remote_description(answer_sdp)
            .await
            .expect("set remote answer");
    }

    fn assert_local_candidates(sdp: &str) {
        let candidates: Vec<_> = sdp
            .lines()
            .filter(|line| line.starts_with("a=candidate:"))
            .collect();
        assert!(!candidates.is_empty(), "expected local ICE host candidate");
        assert!(
            candidates.iter().all(|line| {
                line.split_whitespace()
                    .nth(4)
                    .and_then(|address| address.parse::<IpAddr>().ok())
                    .is_some_and(is_local_candidate_ip)
            }),
            "SDP contained a non-local ICE candidate: {candidates:?}"
        );
    }

    fn is_local_candidate_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => {
                ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
            }
        }
    }

    async fn round_trip_local_rpc_reply(request: ServiceRpcRequest, reply: ServiceRpcReply) {
        let client = local_peer().await;
        let service = local_peer().await;
        let request_frame = request.to_frame().expect("serialize request");
        assert!(request_frame.len() <= MAX_SERVICE_RPC_REQUEST_BYTES);
        let reply_frame = reply.to_frame(&request).expect("serialize reply");
        assert!(reply_frame.len() <= MAX_SERVICE_RPC_RESPONSE_BYTES);

        let (request_tx, request_rx) = oneshot::channel::<Vec<u8>>();
        let (response_tx, response_rx) = oneshot::channel::<Vec<u8>>();
        let request_tx = Arc::new(std::sync::Mutex::new(Some(request_tx)));
        let response_tx = Arc::new(std::sync::Mutex::new(Some(response_tx)));
        let expected_request = request.clone();
        let expected_reply = reply.clone();

        service.on_data_channel(Box::new(move |channel: Arc<RTCDataChannel>| {
            let request_tx = request_tx.clone();
            let reply_frame = reply_frame.clone();
            let expected_request = expected_request.clone();
            let expected_reply = expected_reply.clone();
            Box::pin(async move {
                let channel_for_message = channel.clone();
                channel.on_message(Box::new(move |message| {
                    let request_tx = request_tx.clone();
                    let reply_frame = reply_frame.clone();
                    let expected_request = expected_request.clone();
                    let expected_reply = expected_reply.clone();
                    let channel = channel_for_message.clone();
                    Box::pin(async move {
                        let frame = message.data.to_vec();
                        assert!(frame.len() <= MAX_SERVICE_RPC_REQUEST_BYTES);
                        let parsed = ServiceRpcRequest::from_frame(&frame)
                            .expect("service receives valid typed request");
                        assert_eq!(parsed, expected_request);
                        if let Some(tx) = request_tx.lock().expect("request mutex").take() {
                            let _ = tx.send(frame);
                        }
                        let parsed_reply = ServiceRpcReply::from_frame(&reply_frame, &parsed)
                            .expect("reply matches request");
                        assert_eq!(parsed_reply, expected_reply);
                        channel
                            .send(&Bytes::from(reply_frame))
                            .await
                            .expect("send response frame");
                    })
                }));
            })
        }));

        let data_channel = client
            .create_data_channel("ozma-service-rpc-v1", None)
            .await
            .expect("create client DataChannel");
        let (opened_tx, opened_rx) = oneshot::channel();
        let opened_tx = Arc::new(std::sync::Mutex::new(Some(opened_tx)));
        data_channel.on_open(Box::new(move || {
            let opened_tx = opened_tx.clone();
            Box::pin(async move {
                if let Some(tx) = opened_tx.lock().expect("open mutex").take() {
                    let _ = tx.send(());
                }
            })
        }));
        data_channel.on_message(Box::new(move |message| {
            let response_tx = response_tx.clone();
            Box::pin(async move {
                let frame = message.data.to_vec();
                assert!(frame.len() <= MAX_SERVICE_RPC_RESPONSE_BYTES);
                if let Some(tx) = response_tx.lock().expect("response mutex").take() {
                    let _ = tx.send(frame);
                }
            })
        }));

        exchange_local_sdp(&client, &service).await;
        timeout(TEST_TIMEOUT, opened_rx)
            .await
            .expect("DataChannel open timeout")
            .expect("open callback delivered");
        data_channel
            .send(&Bytes::from(request_frame.clone()))
            .await
            .expect("send request frame");

        let received_request = timeout(TEST_TIMEOUT, request_rx)
            .await
            .expect("request delivery timeout")
            .expect("request callback delivered");
        assert!(received_request.len() <= MAX_SERVICE_RPC_REQUEST_BYTES);
        assert_eq!(
            ServiceRpcRequest::from_frame(&received_request).expect("decode echoed request"),
            request
        );

        let received_response = timeout(TEST_TIMEOUT, response_rx)
            .await
            .expect("response delivery timeout")
            .expect("response callback delivered");
        assert!(received_response.len() <= MAX_SERVICE_RPC_RESPONSE_BYTES);
        assert_eq!(
            ServiceRpcReply::from_frame(&received_response, &request).expect("decode typed reply"),
            reply
        );

        client.close().await.expect("close client peer");
        service.close().await.expect("close service peer");
    }

    #[tokio::test]
    async fn typed_service_rpc_success_round_trips_over_local_data_channel() {
        let request =
            ServiceRpcRequest::controller_summary("local-test-1").expect("valid typed request");
        let response = ServiceRpcResponse::ControllerSummary {
            contract_version: SERVICE_RPC_CONTRACT_VERSION,
            request_id: request.request_id().to_owned(),
            result: ServiceRpcControllerSummary {
                node_count: 2,
                online_node_count: 1,
                active_node_id: Some("node-local-1".to_owned()),
                uptime_seconds: 42,
            },
        };
        round_trip_local_rpc_reply(request, ServiceRpcReply::Success(response)).await;
    }

    #[tokio::test]
    async fn sanitized_service_rpc_error_round_trips_over_local_data_channel() {
        let request = ServiceRpcRequest::nodes_list("local-error-1").expect("valid request");
        let response = ServiceRpcErrorResponse::new(&request, ServiceRpcErrorCode::Unavailable);
        round_trip_local_rpc_reply(request, ServiceRpcReply::Error(response)).await;
    }
}
