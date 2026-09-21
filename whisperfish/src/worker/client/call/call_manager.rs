use libsignal_service::proto::CallMessage;
use ringrtc::{
    lite::http,
    native::{CallStateHandler, GroupUpdateHandler, SignalingSender},
    webrtc::{
        media::{VideoFrame, VideoSink},
        peer_connection_factory::{AudioConfig, PeerConnectionFactory},
    },
};

#[derive(Default, Debug)]
pub struct WhisperfishRingRtcHttpClient {}

impl http::Delegate for WhisperfishRingRtcHttpClient {
    fn send_request(&self, request_id: u32, request: http::Request) {
        // RingRTC uses this delegate for its own HTTP traffic, which today only
        // covers group calls (SFU membership, call links). We don't support
        // those, and never answering is the same as a request that never
        // completes — which is what RingRTC already has to tolerate offline.
        // Do NOT make this a `todo!()`: it runs on RingRTC's worker thread, so
        // a panic here takes down the call machinery rather than one request.
        tracing::warn!(
            request_id,
            method = ?request.method,
            "ignoring RingRTC HTTP request; only 1:1 calls are supported"
        );
    }
}

/// Discards incoming video frames.
///
/// `NativeCallContext` requires a sink even for audio calls. Video rendering
/// isn't wired to QML yet, so frames are counted and dropped — the buffer is
/// shared with the decoder and must be released promptly or video stalls.
#[derive(Clone, Debug, Default)]
struct DiscardingVideoSink {}

impl VideoSink for DiscardingVideoSink {
    fn on_video_frame(&self, _demux_id: ringrtc::lite::sfu::DemuxId, _frame: VideoFrame) {}

    fn box_clone(&self) -> Box<dyn VideoSink> {
        Box::new(self.clone())
    }
}

#[derive(Debug)]
struct WhisperfishSignalingSender {
    client: actix::Addr<crate::worker::ClientActor>,
}

impl SignalingSender for WhisperfishSignalingSender {
    #[tracing::instrument(skip(self, message))]
    fn send_signaling(
        &self,
        recipient_id: &str,
        call_id: ringrtc::common::CallId,
        receiver_device_id: Option<ringrtc::common::DeviceId>,
        message: ringrtc::core::signaling::Message,
    ) -> ringrtc::common::Result<()> {
        let mut message = match message {
            ringrtc::core::signaling::Message::Offer(offer) => {
                use libsignal_service::proto::call_message::Offer;
                use libsignal_service::proto::call_message::offer::Type as OfferType;

                tracing::info!("sending offer");

                let offer = Offer {
                    id: Some(call_id.into()),
                    r#type: Some(
                        match offer.call_media_type {
                            ringrtc::common::CallMediaType::Audio => OfferType::OfferAudioCall,
                            ringrtc::common::CallMediaType::Video => OfferType::OfferVideoCall,
                        }
                        .into(),
                    ),
                    opaque: Some(offer.opaque),
                };
                CallMessage {
                    offer: Some(offer),
                    ..Default::default()
                }
            }
            ringrtc::core::signaling::Message::Answer(answer) => {
                use libsignal_service::proto::call_message::Answer;

                tracing::info!("sending answer");

                let answer = Answer {
                    id: Some(call_id.into()),
                    opaque: Some(answer.opaque),
                };
                CallMessage {
                    answer: Some(answer),
                    ..Default::default()
                }
            }
            ringrtc::core::signaling::Message::Ice(ice) => {
                use libsignal_service::proto::call_message::IceUpdate;

                tracing::info!("sending ICE");

                let ice_update: Vec<_> = ice
                    .candidates
                    .into_iter()
                    .map(|c| IceUpdate {
                        id: Some(call_id.into()),
                        opaque: Some(c.opaque),
                    })
                    .collect();
                CallMessage {
                    ice_update,
                    ..Default::default()
                }
            }
            ringrtc::core::signaling::Message::Hangup(hangup) => {
                use libsignal_service::proto::call_message::Hangup;
                use libsignal_service::proto::call_message::hangup::Type as ProtoHangupType;
                use ringrtc::core::signaling::HangupType;

                tracing::info!("sending hangup");

                let (ty, device_id) = hangup.to_type_and_device_id();
                let hangup = Hangup {
                    id: Some(call_id.into()),
                    device_id,
                    r#type: Some(
                        match ty {
                            HangupType::Normal => ProtoHangupType::HangupNormal,
                            HangupType::AcceptedOnAnotherDevice => ProtoHangupType::HangupAccepted,
                            HangupType::DeclinedOnAnotherDevice => ProtoHangupType::HangupDeclined,
                            HangupType::BusyOnAnotherDevice => ProtoHangupType::HangupBusy,
                            HangupType::NeedPermission => ProtoHangupType::HangupNeedPermission,
                        }
                        .into(),
                    ),
                };
                CallMessage {
                    hangup: Some(hangup),
                    ..Default::default()
                }
            }
            ringrtc::core::signaling::Message::Busy => {
                use libsignal_service::proto::call_message::Busy;

                tracing::info!("sending busy");

                let busy = Busy {
                    id: Some(call_id.into()),
                };
                CallMessage {
                    busy: Some(busy),
                    ..Default::default()
                }
            }
        };
        message.destination_device_id = receiver_device_id;

        self.client.do_send(super::SendCallMessage {
            recipient_id: recipient_id.parse().expect("recipient id is an u32"),
            content: message,
            urgent: false, // TODO: urgency is a param
            call_id,
        });

        Ok(())
    }

    fn send_call_message(
        &self,
        _recipient_id: ringrtc::lite::sfu::UserId,
        _message: Vec<u8>,
        _urgency: ringrtc::core::group_call::SignalingMessageUrgency,
    ) -> ringrtc::common::Result<()> {
        todo!("group calls")
    }

    fn send_call_message_to_group(
        &self,
        _group_id: ringrtc::core::group_call::GroupId,
        _message: Vec<u8>,
        _urgency: ringrtc::core::group_call::SignalingMessageUrgency,
        _recipients_override: std::collections::HashSet<ringrtc::lite::sfu::UserId>,
    ) -> ringrtc::common::Result<()> {
        todo!("group calls")
    }
}

#[derive(Debug)]
struct WhisperfishStateHandler {
    client: actix::Addr<crate::worker::ClientActor>,
}

impl CallStateHandler for WhisperfishStateHandler {
    #[tracing::instrument(skip(self))]
    fn handle_call_state(
        &self,
        remote_peer_id: &str,
        call_id: ringrtc::common::CallId,
        state: ringrtc::native::CallState,
    ) -> ringrtc::common::Result<()> {
        self.client.do_send(crate::worker::client::call::CallState {
            remote_peer_id: remote_peer_id.parse().expect("remote peer id is an u32"),
            call_id: call_id.into(),
            state,
        });
        Ok(())
    }

    // Everything below reports call progress that we don't surface in the UI
    // yet. They must still return `Ok`: RingRTC calls them from its own worker
    // thread during a live call, so a `todo!()` here panics that thread and
    // tears down the call instead of merely skipping an update.

    #[tracing::instrument(skip(self))]
    fn handle_remote_audio_state(
        &self,
        remote_peer_id: &str,
        enabled: bool,
    ) -> ringrtc::common::Result<()> {
        tracing::debug!(enabled, "remote audio state changed");
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    fn handle_remote_video_state(
        &self,
        remote_peer_id: &str,
        enabled: bool,
    ) -> ringrtc::common::Result<()> {
        tracing::debug!(enabled, "remote video state changed");
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    fn handle_remote_sharing_screen(
        &self,
        remote_peer_id: &str,
        enabled: bool,
    ) -> ringrtc::common::Result<()> {
        tracing::debug!(enabled, "remote screen sharing changed");
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    fn handle_network_route(
        &self,
        remote_peer_id: &str,
        network_route: ringrtc::webrtc::peer_connection_observer::NetworkRoute,
    ) -> ringrtc::common::Result<()> {
        // Worth an info: this is the first solid evidence that ICE picked a
        // candidate pair, and the local adapter type says whether the call went
        // direct or through a relay.
        tracing::info!(?network_route, "network route established");
        Ok(())
    }

    fn handle_audio_levels(
        &self,
        _remote_peer_id: &str,
        captured_level: ringrtc::webrtc::peer_connection::AudioLevel,
        received_level: ringrtc::webrtc::peer_connection::AudioLevel,
    ) -> ringrtc::common::Result<()> {
        // The only direct evidence of whether the microphone is actually
        // capturing and whether any remote audio is arriving: `captured` moves
        // when you speak into this device, `received` when the far end does.
        // Interpolated rather than passed as tracing fields because structured
        // fields do not show up in plain `journalctl` output.
        tracing::info!("audio levels: captured={captured_level} received={received_level}");
        Ok(())
    }

    #[tracing::instrument(skip(self))]
    fn handle_low_bandwidth_for_video(
        &self,
        remote_peer_id: &str,
        recovered: bool,
    ) -> ringrtc::common::Result<()> {
        tracing::debug!(recovered, "low bandwidth for video");
        Ok(())
    }
}

#[derive(Debug)]
struct WhisperfishGroupUpdateHandler {
    #[allow(unused)]
    client: actix::Addr<crate::worker::ClientActor>,
}

impl GroupUpdateHandler for WhisperfishGroupUpdateHandler {
    #[tracing::instrument(skip(self, update))]
    fn handle_group_update(
        &self,
        update: ringrtc::native::GroupUpdate,
    ) -> ringrtc::common::Result<()> {
        // Group calls aren't supported; see the HTTP delegate above for why
        // this logs rather than panics.
        tracing::warn!(%update, "ignoring group call update");
        Ok(())
    }
}

/// Builds a fresh [`NativeCallContext`] for a call.
///
/// RingRTC takes the outgoing tracks and ICE servers through the call context,
/// which is only ever handed over via `CallManager::proceed`. The tracks come
/// from the same factory the platform was built with, so the factory has to
/// outlive `new_native_platform` — hence [`NativePlatformParts`].
///
/// [`NativeCallContext`]: ringrtc::native::NativeCallContext
pub fn new_call_context(
    factory: &PeerConnectionFactory,
    ice_servers: Vec<ringrtc::webrtc::peer_connection_factory::IceServer>,
    hide_ip: bool,
) -> anyhow::Result<ringrtc::native::NativeCallContext> {
    let outgoing_audio_track = factory.create_outgoing_audio_track()?;
    let outgoing_video_source = factory.create_outgoing_video_source()?;
    let outgoing_video_track = factory.create_outgoing_video_track(&outgoing_video_source)?;

    Ok(ringrtc::native::NativeCallContext::new(
        hide_ip,
        ice_servers,
        outgoing_audio_track,
        outgoing_video_track,
        Box::new(DiscardingVideoSink::default()),
    ))
}

pub struct NativePlatformParts {
    pub platform: ringrtc::native::NativePlatform,
    /// Cloned handle onto the same factory the platform uses, kept so call
    /// contexts can be built later. `PeerConnectionFactory` is refcounted.
    pub factory: PeerConnectionFactory,
}

pub fn new_native_platform(
    client: actix::Addr<crate::worker::ClientActor>,
) -> anyhow::Result<NativePlatformParts> {
    let connection_factory = PeerConnectionFactory::new(&AudioConfig::default(), false)?;
    let signaling_sender = Box::new(WhisperfishSignalingSender {
        client: client.clone(),
    });
    const SHOULD_ASSUME_MESSAGES_SENT: bool = false;
    let state_handler = Box::new(WhisperfishStateHandler {
        client: client.clone(),
    });
    let group_handler = Box::new(WhisperfishGroupUpdateHandler { client });

    let platform = ringrtc::native::NativePlatform::new(
        connection_factory.clone(),
        signaling_sender,
        SHOULD_ASSUME_MESSAGES_SENT,
        state_handler,
        group_handler,
    );

    Ok(NativePlatformParts {
        platform,
        factory: connection_factory,
    })
}
