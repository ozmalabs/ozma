//! Isolated WebRTC DataChannel transport experiment for controller service RPC.
//!
//! This package deliberately has its own Cargo workspace and lockfile. Its
//! local-only test exercises v2 authenticated channel crypto, the encrypted
//! ClientReady/admission barrier, and encrypted RPC framing over a loopback
//! DataChannel; it is not yet a Connect adapter or a remote-access implementation.

#[path = "../../ozma-client/src/service_rpc.rs"]
pub mod service_rpc;

pub mod adapter_handshake;
pub mod adapter_runtime;
pub mod connect_adapter;
pub mod controller_backend;
pub mod dispatch;

#[path = "../../ozma-client/src/service_channel_crypto.rs"]
pub mod service_channel_crypto;

#[cfg(test)]
mod tests {
    use std::{
        net::IpAddr,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };

    use bytes::Bytes;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    use tokio::{sync::oneshot, time::timeout};
    use webrtc::{
        api::{media_engine::MediaEngine, setting_engine::SettingEngine, APIBuilder},
        data_channel::RTCDataChannel,
        ice_transport::ice_server::RTCIceServer,
        peer_connection::{configuration::RTCConfiguration, RTCPeerConnection},
    };

    use crate::service_channel_crypto::{
        adapter_channel_hello, decode_service_channel_control_message,
        decode_service_channel_handshake_message, encode_service_channel_control_message,
        encode_service_channel_handshake_message, verify_client_channel_proof, AdapterChannelHello,
        ChannelRoleName, ClientChannelHandshake, ClientChannelHello, ClientChannelProof,
        ServiceChannelCipher, ServiceChannelContext, ServiceChannelControlMessage,
        ServiceChannelHandshakeMessage,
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

    struct PreparedChannel {
        context: ServiceChannelContext,
        client_hello: ClientChannelHello,
        adapter_hello: AdapterChannelHello,
        client_public_key: [u8; 32],
        client_proof: ClientChannelProof,
        client_cipher: ServiceChannelCipher,
        adapter_cipher: ServiceChannelCipher,
    }

    fn prepare_channel() -> PreparedChannel {
        let context = ServiceChannelContext {
            session_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            controller_id: uuid::Uuid::new_v4(),
            adapter_id: uuid::Uuid::new_v4(),
            client_nonce: [0x31; 32],
            adapter_challenge: [0; 32],
        };
        let client = ClientChannelHandshake::new(
            context.session_id,
            context.device_id,
            context.controller_id,
            context.adapter_id,
            context.client_nonce,
        )
        .expect("create client channel hello");
        let adapter_pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("create adapter app-signing key");
        let adapter_key = Ed25519KeyPair::from_pkcs8(adapter_pkcs8.as_ref())
            .expect("parse adapter app-signing key");
        let adapter_public_key: [u8; 32] = adapter_key
            .public_key()
            .as_ref()
            .try_into()
            .expect("adapter key width");
        let (adapter_hello, adapter_cipher) =
            adapter_channel_hello(&context, client.hello(), &adapter_key)
                .expect("create signed adapter hello");
        let client_pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("create enrolled client proof key");
        let client_key =
            Ed25519KeyPair::from_pkcs8(client_pkcs8.as_ref()).expect("parse client proof key");
        let client_public_key: [u8; 32] = client_key
            .public_key()
            .as_ref()
            .try_into()
            .expect("client key width");
        let client_hello = client.hello().clone();
        let (client_proof, client_cipher) = client
            .complete(&adapter_hello, &adapter_public_key, |transcript| {
                client_key
                    .sign(transcript)
                    .as_ref()
                    .try_into()
                    .map_err(|_| {
                        crate::service_channel_crypto::ServiceChannelCryptoError::InvalidSignature
                    })
            })
            .expect("verify adapter and sign channel transcript");
        PreparedChannel {
            context,
            client_hello,
            adapter_hello,
            client_public_key,
            client_proof,
            client_cipher,
            adapter_cipher,
        }
    }

    async fn round_trip_local_rpc_reply(request: ServiceRpcRequest, reply: ServiceRpcReply) {
        let client = local_peer().await;
        let service = local_peer().await;
        let request_frame = request.to_frame().expect("serialize request");
        assert!(request_frame.len() <= MAX_SERVICE_RPC_REQUEST_BYTES);
        let reply_frame = reply.to_frame(&request).expect("serialize reply");
        assert!(reply_frame.len() <= MAX_SERVICE_RPC_RESPONSE_BYTES);
        let prepared = prepare_channel();
        let client_cipher = Arc::new(Mutex::new(prepared.client_cipher));
        let adapter_cipher = Arc::new(Mutex::new(prepared.adapter_cipher));
        let consume_complete = Arc::new(AtomicBool::new(false));
        let client_hello_wire = encode_service_channel_handshake_message(
            &ServiceChannelHandshakeMessage::ClientHello(prepared.client_hello.clone()),
        );
        let adapter_hello_wire = encode_service_channel_handshake_message(
            &ServiceChannelHandshakeMessage::AdapterHello(prepared.adapter_hello.clone()),
        );
        let client_finished = client_cipher
            .lock()
            .expect("client cipher mutex")
            .finished(ChannelRoleName::Client);
        let client_proof_wire = encode_service_channel_handshake_message(
            &ServiceChannelHandshakeMessage::ClientProof {
                proof: prepared.client_proof.clone(),
                finished: client_finished,
            },
        );
        let adapter_finished = adapter_cipher
            .lock()
            .expect("adapter cipher mutex")
            .finished(ChannelRoleName::Adapter);
        let adapter_finished_wire = encode_service_channel_handshake_message(
            &ServiceChannelHandshakeMessage::AdapterFinished(adapter_finished),
        );

        let (request_tx, request_rx) = oneshot::channel::<Vec<u8>>();
        let (response_tx, response_rx) = oneshot::channel::<Vec<u8>>();
        let request_tx = Arc::new(std::sync::Mutex::new(Some(request_tx)));
        let response_tx = Arc::new(std::sync::Mutex::new(Some(response_tx)));
        let (handshake_tx, handshake_rx) = oneshot::channel();
        let handshake_tx = Arc::new(Mutex::new(Some(handshake_tx)));
        let expected_request = request.clone();
        let expected_reply = reply.clone();
        let expected_client_hello = prepared.client_hello.clone();
        let expected_adapter_hello = prepared.adapter_hello.clone();
        let expected_client_proof = prepared.client_proof.clone();
        let expected_client_public_key = prepared.client_public_key;
        let mut proof_context = prepared.context.clone();
        proof_context.adapter_challenge = prepared.adapter_hello.adapter_challenge;
        let adapter_cipher_for_service = adapter_cipher.clone();
        let consume_for_service = consume_complete.clone();
        let adapter_hello_wire_for_service = adapter_hello_wire.clone();
        let adapter_finished_wire_for_service = adapter_finished_wire.clone();
        let expected_adapter_hello_for_client = expected_adapter_hello.clone();

        service.on_data_channel(Box::new(move |channel: Arc<RTCDataChannel>| {
            let request_tx = request_tx.clone();
            let reply_frame = reply_frame.clone();
            let expected_request = expected_request.clone();
            let expected_reply = expected_reply.clone();
            let expected_client_hello = expected_client_hello.clone();
            let expected_adapter_hello = expected_adapter_hello.clone();
            let expected_client_proof = expected_client_proof.clone();
            let expected_client_public_key = expected_client_public_key;
            let proof_context = proof_context.clone();
            let adapter_cipher = adapter_cipher_for_service.clone();
            let consume_complete = consume_for_service.clone();
            let adapter_hello_wire = adapter_hello_wire_for_service.clone();
            let adapter_finished_wire = adapter_finished_wire_for_service.clone();
            Box::pin(async move {
                let channel_for_message = channel.clone();
                channel.on_message(Box::new(move |message| {
                    let request_tx = request_tx.clone();
                    let reply_frame = reply_frame.clone();
                    let expected_request = expected_request.clone();
                    let expected_reply = expected_reply.clone();
                    let expected_client_hello = expected_client_hello.clone();
                    let expected_adapter_hello = expected_adapter_hello.clone();
                    let expected_client_proof = expected_client_proof.clone();
                    let expected_client_public_key = expected_client_public_key;
                    let proof_context = proof_context.clone();
                    let adapter_cipher = adapter_cipher.clone();
                    let consume_complete = consume_complete.clone();
                    let adapter_hello_wire = adapter_hello_wire.clone();
                    let adapter_finished_wire = adapter_finished_wire.clone();
                    let channel = channel_for_message.clone();
                    Box::pin(async move {
                        let wire = message.data.to_vec();
                        if let Ok(handshake) = decode_service_channel_handshake_message(&wire) {
                            match handshake {
                                ServiceChannelHandshakeMessage::ClientHello(hello) => {
                                    assert_eq!(hello, expected_client_hello);
                                    channel
                                        .send(&Bytes::from(adapter_hello_wire.clone()))
                                        .await
                                        .expect("send adapter channel hello");
                                    return;
                                }
                                ServiceChannelHandshakeMessage::ClientProof { proof, finished } => {
                                    assert_eq!(proof, expected_client_proof);
                                    verify_client_channel_proof(
                                        &proof_context,
                                        &expected_client_hello,
                                        &expected_adapter_hello,
                                        &expected_client_public_key,
                                        &proof,
                                    )
                                    .expect("verify client transcript proof before consume");
                                    adapter_cipher
                                        .lock()
                                        .expect("adapter cipher mutex")
                                        .verify_finished(ChannelRoleName::Client, &finished)
                                        .expect("verify client Finished before consume");
                                    channel
                                        .send(&Bytes::from(adapter_finished_wire.clone()))
                                        .await
                                        .expect("send adapter Finished");
                                    return;
                                }
                                other => panic!("unexpected client handshake message: {other:?}"),
                            }
                        }
                        if !consume_complete.load(Ordering::SeqCst) {
                            let plaintext = adapter_cipher
                                .lock()
                                .expect("adapter cipher mutex")
                                .decrypt(&wire)
                                .expect("decrypt client readiness control");
                            assert_eq!(
                                decode_service_channel_control_message(&plaintext),
                                Ok(ServiceChannelControlMessage::ClientReady)
                            );
                            // The grant is consumed only after the client has
                            // verified AdapterFinished and acknowledged readiness.
                            consume_complete.store(true, Ordering::SeqCst);
                            let admitted = encode_service_channel_control_message(
                                ServiceChannelControlMessage::Admitted,
                            );
                            let encrypted = adapter_cipher
                                .lock()
                                .expect("adapter cipher mutex")
                                .encrypt(&admitted)
                                .expect("encrypt admission control");
                            channel
                                .send(&Bytes::from(encrypted))
                                .await
                                .expect("send admitted control");
                            return;
                        }
                        let frame = adapter_cipher
                            .lock()
                            .expect("adapter cipher mutex")
                            .decrypt(&wire)
                            .expect("decrypt client RPC frame");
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
                        let encrypted_reply = adapter_cipher
                            .lock()
                            .expect("adapter cipher mutex")
                            .encrypt(&reply_frame)
                            .expect("encrypt adapter RPC frame");
                        channel
                            .send(&Bytes::from(encrypted_reply))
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
        let data_channel_for_open = data_channel.clone();
        let (opened_tx, opened_rx) = oneshot::channel();
        let hello_for_open = client_hello_wire.clone();
        let opened_tx = Arc::new(std::sync::Mutex::new(Some(opened_tx)));
        data_channel.on_open(Box::new(move || {
            let opened_tx = opened_tx.clone();
            let hello = hello_for_open.clone();
            let channel = data_channel_for_open.clone();
            Box::pin(async move {
                channel
                    .send(&Bytes::from(hello))
                    .await
                    .expect("send client channel hello");
                if let Some(tx) = opened_tx.lock().expect("open mutex").take() {
                    let _ = tx.send(());
                }
            })
        }));
        let client_cipher_for_message = client_cipher.clone();
        let consume_for_client = consume_complete.clone();
        let data_channel_for_message = data_channel.clone();
        data_channel.on_message(Box::new(move |message| {
            let response_tx = response_tx.clone();
            let client_cipher = client_cipher_for_message.clone();
            let expected_adapter_hello = expected_adapter_hello_for_client.clone();
            let client_proof_wire = client_proof_wire.clone();
            let handshake_tx = handshake_tx.clone();
            let consume_complete = consume_for_client.clone();
            let channel = data_channel_for_message.clone();
            Box::pin(async move {
                let wire = message.data.to_vec();
                if let Ok(handshake) = decode_service_channel_handshake_message(&wire) {
                    match handshake {
                        ServiceChannelHandshakeMessage::AdapterHello(hello) => {
                            assert_eq!(hello, expected_adapter_hello);
                            channel
                                .send(&Bytes::from(client_proof_wire))
                                .await
                                .expect("send client proof and Finished");
                            return;
                        }
                        ServiceChannelHandshakeMessage::AdapterFinished(finished) => {
                            client_cipher
                                .lock()
                                .expect("client cipher mutex")
                                .verify_finished(ChannelRoleName::Adapter, &finished)
                                .expect("verify adapter Finished before RPC");
                            let ready = encode_service_channel_control_message(
                                ServiceChannelControlMessage::ClientReady,
                            );
                            let encrypted = client_cipher
                                .lock()
                                .expect("client cipher mutex")
                                .encrypt(&ready)
                                .expect("encrypt client readiness control");
                            channel
                                .send(&Bytes::from(encrypted))
                                .await
                                .expect("send client readiness control");
                            return;
                        }
                        other => panic!("unexpected adapter handshake message: {other:?}"),
                    }
                }
                let frame = client_cipher
                    .lock()
                    .expect("client cipher mutex")
                    .decrypt(&wire)
                    .expect("decrypt adapter channel frame");
                if let Ok(control) = decode_service_channel_control_message(&frame) {
                    assert_eq!(control, ServiceChannelControlMessage::Admitted);
                    if let Some(tx) = handshake_tx.lock().expect("handshake mutex").take() {
                        let _ = tx.send(());
                    }
                    return;
                }
                assert!(consume_complete.load(Ordering::SeqCst));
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
        timeout(TEST_TIMEOUT, handshake_rx)
            .await
            .expect("channel handshake timeout")
            .expect("handshake callback delivered");
        assert!(consume_complete.load(Ordering::SeqCst));
        let encrypted_request = client_cipher
            .lock()
            .expect("client cipher mutex")
            .encrypt(&request_frame)
            .expect("encrypt client RPC frame");
        data_channel
            .send(&Bytes::from(encrypted_request))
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
