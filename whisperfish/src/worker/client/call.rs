use std::convert::TryFrom;

use crate::store::orm::{self, Recipient};
use actix::prelude::*;
use chrono::Utc;
use libsignal_service::{
    ServiceIdExt,
    configuration::Endpoint,
    content::Metadata,
    proto::{
        CallMessage,
        call_message::{Answer, Busy, Hangup, IceUpdate, Offer, offer},
    },
    protocol::{DeviceId, ServiceIdKind},
    push_service::{DEFAULT_DEVICE_ID, HttpAuthOverride, PushService},
};
use ringrtc::{
    common::{CallConfig, CallId, CallMediaType},
    core::{
        call_manager::CallManager,
        signaling::{
            IceCandidate, ReceivedAnswer, ReceivedBusy, ReceivedHangup, ReceivedIce, ReceivedOffer,
        },
    },
    lite::http::DelegatingClient,
    webrtc::peer_connection_factory::{IceServer, PeerConnectionFactory},
};

use super::{Notification, message_notification};

mod call_manager;

#[derive(Debug)]
pub(super) struct WhisperfishCallManager {
    manager: CallManager<ringrtc::native::NativePlatform>,
    /// Kept alive so a [`NativeCallContext`] can be built per call; see
    /// [`WhisperfishCallManager::proceed`].
    ///
    /// [`NativeCallContext`]: ringrtc::native::NativeCallContext
    factory: PeerConnectionFactory,
}

impl WhisperfishCallManager {
    pub fn new(client: actix::Addr<super::ClientActor>) -> Self {
        init_webrtc_logging();

        let parts = call_manager::new_native_platform(client).unwrap();
        let client = DelegatingClient::new(call_manager::WhisperfishRingRtcHttpClient::default());
        Self {
            manager: CallManager::new(parts.platform, client).expect("initialized call manager"),
            factory: parts.factory,
        }
    }

    /// Hand RingRTC the call context so it can build a PeerConnection.
    ///
    /// RingRTC's native platform deliberately splits call setup in two: it
    /// reports `Incoming`/`Outgoing` and then *waits* for the app to proceed,
    /// which is the app's chance to ask for permission or fetch ICE servers
    /// first. Until `proceed` lands there is no PeerConnection, so no SDP offer
    /// is ever produced and the call dies as `EndReason::InternalFailure`.
    ///
    /// This is exactly the handshake `ringrtc/src/rust/src/bin/direct.rs` does.
    fn proceed(
        &mut self,
        call_id: CallId,
        ice_servers: Vec<IceServer>,
        hide_ip: bool,
    ) -> anyhow::Result<()> {
        let context = call_manager::new_call_context(&self.factory, ice_servers, hide_ip)?;
        // The last argument is the audio level reporting interval, and it must
        // stay None. Asking for levels makes RingRTC call
        // PeerConnection::get_audio_levels() on its tick, which crashes this
        // build of WebRTC outright: the process dies the instant the call
        // reaches Connected, with no Rust panic and no backtrace, because the
        // fault is on the C++ side of the FFI. Tried it as a diagnostic for a
        // silent call and it cost a debugging round; don't repeat it without
        // first checking that libwebrtc.a actually implements that call.
        self.manager
            .proceed(call_id, context, CallConfig::default(), None)?;
        Ok(())
    }
}

/// Surfaces RingRTC/WebRTC's own internal logging (ICE candidate pairs, DTLS
/// handshake progress, RTP/RTCP stats) through the same tracing output
/// everything else uses.
///
/// Without this, we only ever see the four or five high-level events
/// `whisperfish::worker::client::call` itself logs (Ringing/Connected/...).
/// That was enough to find the two bugs that kept calls from connecting at
/// all (a missing `proceed()`, then a missing `message_sent()`), but it is
/// blind to anything that goes wrong *inside* WebRTC's own ICE/DTLS/RTP
/// machinery -- exactly the layer that matters once a call reaches
/// `Connected` on our side but the remote party never sees it connect.
///
/// RingRTC's bridge speaks the plain `log` facade, not `tracing`, so this
/// also needs `tracing_log::LogTracer` to forward `log` records into the
/// same subscriber. Idempotent: `WhisperfishCallManager::new()` should only
/// ever run once, but nothing here would go wrong if it somehow ran twice.
fn init_webrtc_logging() {
    if let Err(e) = tracing_log::LogTracer::init() {
        tracing::debug!("webrtc log bridge already installed: {e}");
    }
    ringrtc::webrtc::logging::set_logger(log::LevelFilter::Debug);
}

impl super::ClientActor {
    fn call_state(&mut self) -> &mut WhisperfishCallManager {
        self.call_state.as_mut().expect("initialized call state")
    }

    /// Dispatch the CallMessage to the appropriate handlers.
    pub(super) fn handle_call_message(
        &mut self,
        ctx: &mut <Self as actix::Actor>::Context,
        metadata: Metadata,
        call: CallMessage,
    ) {
        // XXX is this unwrap_or correct?
        let destination_id = call
            .destination_device_id
            .map(|id| DeviceId::try_from(id).unwrap())
            .unwrap_or(*DEFAULT_DEVICE_ID);

        if call.destination_device_id.is_none() {
            tracing::warn!("CallMessage did not have a destination_device_id set. Defaulting.");
        }

        let num_fields_set = [
            call.offer.is_some(),
            call.answer.is_some(),
            !call.ice_update.is_empty(),
        ]
        .iter()
        .filter(|&&x| x)
        .count();

        let _span =
            tracing::trace_span!("handle_call_message", sender = ?metadata.sender, ?destination_id)
                .entered();

        if num_fields_set > 1 {
            tracing::warn!(
                call=?call,
                "CallMessage has more than one field set.  Handling all, but this is unexpected.",
            );
        }

        let peer = self
            .storage
            .as_ref()
            .expect("initialized storage")
            .fetch_or_insert_recipient_by_address(&metadata.sender);

        if let Some(offer) = call.offer {
            self.handle_call_offer(ctx, &metadata, destination_id, &peer, offer);
        }

        if let Some(answer) = call.answer {
            self.handle_call_answer(ctx, &metadata, destination_id, &peer, answer);
        }

        if !call.ice_update.is_empty() {
            self.handle_call_ice(ctx, &metadata, destination_id, &peer, call.ice_update);
        }

        if let Some(busy) = call.busy {
            self.handle_call_busy(ctx, &metadata, destination_id, &peer, busy);
        }

        if let Some(hangup) = call.hangup {
            self.handle_call_hangup(ctx, &metadata, destination_id, &peer, hangup);
        }

        if let Some(opaque) = call.opaque {
            tracing::info!("{} sent an opaque message.", peer);

            let Some(opaque) = opaque.data else {
                tracing::warn!("Opaque message did not have data. Ignoring.");
                return;
            };

            let age = Utc::now() - metadata.client_timestamp;

            let local_device_id = self.config.get_device_id();

            self.call_state()
                .manager
                .received_call_message(
                    metadata.sender.raw_uuid().into_bytes().to_vec(),
                    metadata.sender_device.into(),
                    local_device_id.into(),
                    opaque,
                    age.to_std().unwrap_or(std::time::Duration::ZERO),
                )
                .expect("handled opaque message");
        }
    }

    // Equiv. of WebRtcActionProcessor::handleReceivedOffer
    #[tracing::instrument(skip(self, _ctx, metadata, _destination_device_id))]
    fn handle_call_offer(
        &mut self,
        _ctx: &mut <Self as actix::Actor>::Context,
        metadata: &Metadata,
        _destination_device_id: DeviceId,
        peer: &Recipient,
        offer: Offer,
    ) {
        tracing::info!("{} is calling.", peer);
        // TODO: decline call if:
        // - [ ] Call is not from a trusted contact
        // - [ ] Phone is already in a call (from any other Telepathy client)
        // - [X] No opaque data is provided
        // - [ ] Recipient is blocked through a notification profile
        // - [ ] Recipient session is not muted (notification profile?)
        // Otherwise: ring!

        let Some(call_id) = offer.id.map(CallId::from) else {
            tracing::warn!("Call offer did not have a call ID. Ignoring.");
            return;
        };
        let _span = tracing::trace_span!("processing offer with id", call_id = ?call_id).entered();

        let storage = self.storage.clone().expect("initialized storage");

        let ringer_recipient = storage.fetch_or_insert_recipient_by_address(&metadata.sender);

        let sent_time = metadata.client_timestamp;
        let age = Utc::now() - sent_time;
        let seconds = std::cmp::max(age.num_seconds(), 0);
        tracing::debug!(
            %sent_time,
            ringer = %ringer_recipient,
            "Call offer is {seconds} seconds old.",
        );

        let call_media_type = match offer.r#type() {
            offer::Type::OfferAudioCall => CallMediaType::Audio,
            offer::Type::OfferVideoCall => CallMediaType::Video,
        };

        let Some(opaque) = offer.opaque else {
            tracing::warn!("Call offer did not have opaque data. Ignoring.");
            return;
        };

        let offer = match ringrtc::core::signaling::Offer::new(call_media_type, opaque) {
            Ok(x) => x,
            Err(e) => {
                tracing::error!("Failed to parse call offer: {:?}", e);
                return;
            }
        };
        let remote_peer = peer.id.to_string();
        let mut call_manager = self.call_state().manager.clone();

        let protocol_address = peer
            .to_service_address()
            .expect("existing session for peer")
            .to_protocol_address(*DEFAULT_DEVICE_ID)
            .expect("valid protocol address");
        let self_device_id = self.config.get_device_id();
        let sender_device_id = metadata.sender_device;
        // Calling is ACI-only in real Signal clients: it requires an already
        // established (ACI) conversation, so there's no such thing as a call
        // over a PNI-only, not-yet-accepted contact. Using whichever service
        // ID the envelope happened to be addressed to (metadata.destination)
        // would make us derive the Signal Calling SRTP key from our PNI
        // identity keypair whenever it's PNI-addressed, while the real peer
        // unconditionally uses our ACI identity on their end -- each side's
        // own handshake "succeeds," but the derived keys never match
        // (libsrtp err=7, "Failed to unprotect SRTP/SRTCP packet").
        if metadata.destination.kind() != ServiceIdKind::Aci {
            // ServiceIdKind doesn't derive Debug; only Aci/Pni exist, so
            // failing the check above already tells us which one this is.
            tracing::warn!("call offer envelope was PNI-addressed; using ACI identity anyway");
        }
        let protocol_storage = storage.aci_or_pni(ServiceIdKind::Aci);

        let receive_offer = async move {
            use libsignal_service::protocol::IdentityKeyStore;

            let receiver_identity_key: Vec<u8> = protocol_storage
                .get_identity_key_pair()
                .await
                .expect("identity stored")
                .public_key()
                .serialize()
                .into();
            let sender_identity_key: Vec<u8> = protocol_storage
                .get_identity(&protocol_address)
                .await
                .expect("protocol store")
                .expect("identity exists for remote peer")
                .serialize()
                .into();
            // Temporary diagnostic: RingRTC's Signal Calling SRTP key is an
            // HKDF over these bytes plus an X25519 ECDH shared secret. Identity
            // keys are public, so logging them in full is not a secrecy
            // concern -- this is here to catch a length/format bug (a
            // correctly serialized IdentityKey is 33 bytes: a 1-byte DJB type
            // prefix + the 32-byte Curve25519 public key).
            tracing::warn!(
                receiver_identity_key = %hex::encode(&receiver_identity_key),
                receiver_identity_key_len = receiver_identity_key.len(),
                sender_identity_key = %hex::encode(&sender_identity_key),
                sender_identity_key_len = sender_identity_key.len(),
                "DIAGNOSTIC: identity keys for offer SRTP key derivation",
            );

            let received_offer = ReceivedOffer {
                offer,
                age: age.to_std().unwrap_or(std::time::Duration::ZERO),
                sender_device_id: sender_device_id.into(),
                receiver_device_id: self_device_id.into(),
                receiver_device_is_primary: self_device_id == *DEFAULT_DEVICE_ID,
                sender_identity_key,
                receiver_identity_key,
            };

            call_manager
                .received_offer(remote_peer, call_id, received_offer)
                .expect("handled call offer");
        };
        actix::spawn(receive_offer);
    }

    #[tracing::instrument(skip(self, _ctx, metadata, _destination_device_id))]
    fn handle_call_answer(
        &mut self,
        _ctx: &mut <Self as actix::Actor>::Context,
        metadata: &Metadata,
        _destination_device_id: DeviceId,
        peer: &Recipient,
        answer: Answer,
    ) {
        tracing::info!("{} answered.", peer);
        let Some(call_id) = answer.id.map(CallId::from) else {
            tracing::warn!("Call answer did not have a call ID. Ignoring.");
            return;
        };

        let mut manager = self.call_state().manager.clone();

        let Some(opaque) = answer.opaque else {
            tracing::warn!("Call answer did not have opaque data. Ignoring.");
            return;
        };

        let protocol_address = peer
            .to_service_address()
            .expect("existing session for peer")
            .to_protocol_address(*DEFAULT_DEVICE_ID)
            .expect("valid protocol address");

        // See the matching comment in handle_call_offer: calling is ACI-only.
        if metadata.destination.kind() != ServiceIdKind::Aci {
            tracing::warn!("call answer envelope was PNI-addressed; using ACI identity anyway");
        }
        let protocol_storage = self
            .storage
            .as_ref()
            .expect("storage initialized")
            .aci_or_pni(ServiceIdKind::Aci);
        let sender_device_id = metadata.sender_device;

        let handle_answer = async move {
            use libsignal_service::protocol::IdentityKeyStore;

            let receiver_identity_key: Vec<u8> = protocol_storage
                .get_identity_key_pair()
                .await
                .expect("identity stored")
                .public_key()
                .serialize()
                .into();
            let sender_identity_key: Vec<u8> = protocol_storage
                .get_identity(&protocol_address)
                .await
                .expect("protocol store")
                .expect("identity exists for remote peer")
                .serialize()
                .into();
            // See the matching diagnostic in handle_call_offer.
            tracing::warn!(
                receiver_identity_key = %hex::encode(&receiver_identity_key),
                receiver_identity_key_len = receiver_identity_key.len(),
                sender_identity_key = %hex::encode(&sender_identity_key),
                sender_identity_key_len = sender_identity_key.len(),
                "DIAGNOSTIC: identity keys for answer SRTP key derivation",
            );

            let answer = ReceivedAnswer {
                answer: ringrtc::core::signaling::Answer::new(opaque).expect("parsed answer"),
                sender_device_id: sender_device_id.into(),
                sender_identity_key,
                receiver_identity_key,
            };

            manager
                .received_answer(call_id, answer)
                .expect("handled call answer");
        };
        actix::spawn(handle_answer);
    }

    #[tracing::instrument(
        skip(self, _ctx, metadata, _destination_device_id, ice_updates),
        fields(number_ice_updates = ice_updates.len()),
    )]
    fn handle_call_ice(
        &mut self,
        _ctx: &mut <Self as actix::Actor>::Context,
        metadata: &Metadata,
        _destination_device_id: DeviceId,
        peer: &Recipient,
        ice_updates: Vec<IceUpdate>,
    ) {
        tracing::info!("{} is sending ICE updates.", peer);
        for update in ice_updates {
            let Some(id) = update.id else {
                tracing::warn!("ICE update did not have an ID. Ignoring.");
                continue;
            };
            let call_id = CallId::from(id);
            let Some(opaque) = update.opaque else {
                tracing::warn!("ICE update did not have opaque data. Ignoring.");
                continue;
            };
            let received_ice = ReceivedIce {
                ice: ringrtc::core::signaling::Ice {
                    candidates: vec![IceCandidate::new(opaque)],
                },
                sender_device_id: metadata.sender_device.into(),
            };
            self.call_state()
                .manager
                .received_ice(call_id, received_ice)
                .expect("handled ICE update");
        }
    }

    #[tracing::instrument(skip(self, _ctx, metadata, _destination_device_id))]
    fn handle_call_busy(
        &mut self,
        _ctx: &mut <Self as actix::Actor>::Context,
        metadata: &Metadata,
        _destination_device_id: DeviceId,
        peer: &Recipient,
        busy: Busy,
    ) {
        tracing::info!("{} is busy.", peer);
        let Some(call_id) = busy.id.map(CallId::from) else {
            tracing::warn!("Busy message did not have a call ID. Ignoring.");
            return;
        };
        self.call_state()
            .manager
            .received_busy(
                call_id,
                ReceivedBusy {
                    sender_device_id: metadata.sender_device.into(),
                },
            )
            .expect("handled busy message");
    }

    #[tracing::instrument(skip(self, _ctx, metadata, _destination_device_id))]
    fn handle_call_hangup(
        &mut self,
        _ctx: &mut <Self as actix::Actor>::Context,
        metadata: &Metadata,
        _destination_device_id: DeviceId,
        peer: &Recipient,
        hangup: Hangup,
    ) {
        use libsignal_service::proto::call_message::hangup::Type as ProtoHangupType;
        use ringrtc::core::signaling::Hangup;

        tracing::info!("{} hung up.", peer);
        let Some(call_id) = hangup.id.map(CallId::from) else {
            tracing::warn!("Hangup message did not have a call ID. Ignoring.");
            return;
        };
        let hangup = match hangup.r#type() {
            ProtoHangupType::HangupNormal => Hangup::Normal,
            ProtoHangupType::HangupAccepted => Hangup::AcceptedOnAnotherDevice(
                hangup.device_id.expect("device_id set for accepted hangup") as u32,
            ),
            ProtoHangupType::HangupDeclined => Hangup::DeclinedOnAnotherDevice(
                hangup.device_id.expect("device_id set for declined hangup") as u32,
            ),
            ProtoHangupType::HangupBusy => Hangup::BusyOnAnotherDevice(
                hangup.device_id.expect("device_id set for busy hangup") as u32,
            ),
            ProtoHangupType::HangupNeedPermission => Hangup::NeedPermission(hangup.device_id),
        };
        self.call_state()
            .manager
            .received_hangup(
                call_id,
                ReceivedHangup {
                    sender_device_id: metadata.sender_device.into(),
                    hangup,
                },
            )
            .expect("handled hangup message");
    }
}

#[derive(actix::Message)]
#[rtype(result = "()")]
// XXX Should probably also include the arrival/server timestamp!
pub struct CallState {
    remote_peer_id: i32,
    call_id: CallId,
    state: ringrtc::native::CallState,
}

#[derive(actix::Message)]
#[rtype(result = "()")]
pub struct AnswerCall {
    pub call_id: CallId,
}

#[derive(actix::Message)]
#[rtype(result = "()")]
pub struct HangupCall {
    pub call_id: CallId,
}

#[derive(actix::Message)]
#[rtype(result = "()")]
pub struct InitiateCall {
    pub recipient_id: i32,
    pub r#type: CallMediaType,
}

fn call_type_from_call_media_type(media_type: &CallMediaType) -> orm::CallType {
    match media_type {
        CallMediaType::Audio => orm::CallType::Audio,
        CallMediaType::Video => orm::CallType::Video,
    }
}

impl Handler<CallState> for super::ClientActor {
    type Result = ();

    #[tracing::instrument(skip(self, ctx))]
    fn handle(
        &mut self,
        CallState {
            remote_peer_id,
            call_id,
            state,
        }: CallState,
        ctx: &mut Self::Context,
    ) -> Self::Result {
        // Map the call state to the message and call storage
        let storage = self.storage.as_ref().expect("initialized storage");
        match &state {
            ringrtc::native::CallState::Incoming(media) => {
                let (session, _call_id) = storage.insert_one_to_one_call(
                    call_id.into(),
                    // XXX
                    Utc::now().naive_utc(),
                    remote_peer_id,
                    call_type_from_call_media_type(media),
                    false,
                    orm::EventType::Ringing,
                    // XXX: unidentified?
                    false,
                );
                let sender_recipient = storage.fetch_recipient_by_id(remote_peer_id);

                let notification_type = match *media {
                    CallMediaType::Video => Notification::VideoCall,
                    CallMediaType::Audio => Notification::AudioCall,
                };

                let notification =
                    message_notification(notification_type, session, sender_recipient, None, None);

                self.inner.pinned().borrow_mut().notifyMessage(notification);
            }
            ringrtc::native::CallState::Outgoing(media) => {
                storage.insert_one_to_one_call(
                    call_id.into(),
                    // XXX
                    Utc::now().naive_utc(),
                    remote_peer_id,
                    call_type_from_call_media_type(media),
                    true,
                    orm::EventType::Ringing,
                    // XXX: unidentified?
                    false,
                );
            }
            ringrtc::native::CallState::Ended(reason) => {
                // TODO: insert updates
                match reason {
                    ringrtc::native::EndReason::LocalHangup
                    | ringrtc::native::EndReason::RemoteHangup
                    | ringrtc::native::EndReason::RemoteHangupNeedPermission
                    | ringrtc::native::EndReason::Declined
                    | ringrtc::native::EndReason::Busy
                    | ringrtc::native::EndReason::Glare
                    | ringrtc::native::EndReason::ReCall
                    | ringrtc::native::EndReason::ReceivedOfferExpired { age: _ }
                    | ringrtc::native::EndReason::ReceivedOfferWhileActive
                    | ringrtc::native::EndReason::ReceivedOfferWithGlare
                    | ringrtc::native::EndReason::SignalingFailure
                    | ringrtc::native::EndReason::GlareFailure
                    | ringrtc::native::EndReason::ConnectionFailure
                    | ringrtc::native::EndReason::InternalFailure
                    | ringrtc::native::EndReason::Timeout
                    | ringrtc::native::EndReason::AcceptedOnAnotherDevice
                    | ringrtc::native::EndReason::DeclinedOnAnotherDevice
                    | ringrtc::native::EndReason::BusyOnAnotherDevice => {
                        tracing::warn!("Call ended, unprocessed reason: {:?}", reason);
                    }
                }
            }
            ringrtc::native::CallState::Ringing
            | ringrtc::native::CallState::Connected
            | ringrtc::native::CallState::Connecting
            | ringrtc::native::CallState::Concluded => {
                // Progress notifications; RingRTC drives the media itself, so
                // there is nothing for the store to do here.
                tracing::info!("call state: {state:?}");
            }
        }

        // RingRTC reports the call and then waits for us to hand it a call
        // context before it will build a PeerConnection. Do that off the back
        // of this message rather than inline: fetching ICE servers is a network
        // round trip, and RingRTC explicitly allows proceed() to be deferred.
        if matches!(
            state,
            ringrtc::native::CallState::Incoming(_) | ringrtc::native::CallState::Outgoing(_)
        ) {
            ctx.notify(ProceedWithCall { call_id });
        }

        // Map the call state to the UI
        self.calls_model
            .pinned()
            .borrow_mut()
            .handle_state(remote_peer_id, call_id, state);
    }
}

/// Signal's ICE (STUN/TURN) relay credentials, from `GET /v2/calling/relays`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallingRelay {
    username: String,
    password: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    urls_with_ips: Vec<String>,
    #[serde(default)]
    hostname: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct CallingRelays {
    #[serde(default)]
    relays: Vec<CallingRelay>,
}

impl CallingRelay {
    /// Signal hands out each relay twice over: once by hostname, and once by
    /// pre-resolved IP with the hostname carried alongside for TLS. The second
    /// form lets a call connect without a DNS lookup, so offer both.
    fn to_ice_servers(&self) -> Vec<IceServer> {
        let mut servers = Vec::with_capacity(2);
        if !self.urls.is_empty() {
            servers.push(IceServer::new(
                self.username.clone(),
                self.password.clone(),
                String::new(),
                self.urls.clone(),
            ));
        }
        if !self.urls_with_ips.is_empty() {
            servers.push(IceServer::new(
                self.username.clone(),
                self.password.clone(),
                self.hostname.clone().unwrap_or_default(),
                self.urls_with_ips.clone(),
            ));
        }
        servers
    }
}

#[derive(actix::Message)]
#[rtype(result = "()")]
struct ProceedWithCall {
    call_id: CallId,
}

impl Handler<ProceedWithCall> for super::ClientActor {
    type Result = ResponseActFuture<Self, ()>;

    #[tracing::instrument(skip(self, _ctx))]
    fn handle(
        &mut self,
        ProceedWithCall { call_id }: ProceedWithCall,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        // authenticated_service() panics without credentials, and this runs on
        // the actor that carries the whole client — losing it would take
        // messaging down with the call.
        let service = if self.credentials.is_some() {
            Some(self.authenticated_service())
        } else {
            None
        };

        Box::pin(
            async move {
                match service {
                    Some(service) => fetch_ice_servers(service).await,
                    None => Err(anyhow::anyhow!("not registered")),
                }
            }
            .into_actor(self)
            .map(move |relays, act, _ctx| {
                let ice_servers = match relays {
                    Ok(relays) => relays,
                    Err(e) => {
                        // Not fatal: without relays a call can still connect
                        // over host candidates on the same network. It will
                        // fail across NAT, which is what the warning is for.
                        tracing::warn!(
                            "could not fetch ICE servers ({e}); \
                             proceeding with host candidates only"
                        );
                        Vec::new()
                    }
                };

                // "Always relay" is not exposed as a setting yet; allowing a
                // direct connection is Signal's own default.
                const HIDE_IP: bool = false;

                if let Err(e) = act.call_state().proceed(call_id, ice_servers, HIDE_IP) {
                    tracing::error!("could not proceed with call: {e}");
                }
            }),
        )
    }
}

#[tracing::instrument(skip(service))]
async fn fetch_ice_servers(service: PushService) -> anyhow::Result<Vec<IceServer>> {
    let response = service
        .request(
            reqwest::Method::GET,
            Endpoint::service("/v2/calling/relays"),
            HttpAuthOverride::NoOverride,
        )?
        .send()
        .await?
        .error_for_status()?;

    let relays: CallingRelays = response.json().await?;
    let ice_servers: Vec<_> = relays
        .relays
        .iter()
        .flat_map(CallingRelay::to_ice_servers)
        .collect();

    tracing::info!("fetched {} ICE server entries", ice_servers.len());
    Ok(ice_servers)
}

impl Handler<AnswerCall> for super::ClientActor {
    type Result = ();

    #[tracing::instrument(skip(self, _ctx))]
    fn handle(
        &mut self,
        AnswerCall { call_id }: AnswerCall,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        tracing::info!("accepting call");
        // `proceed` already ran when the call was reported as Incoming, so the
        // PeerConnection exists by now and this only flips it to accepted.
        let call_state = self.call_state();
        call_state
            .manager
            .accept_call(call_id)
            .expect("answered call");
    }
}

impl Handler<HangupCall> for super::ClientActor {
    type Result = ();

    #[tracing::instrument(skip(self, _ctx))]
    fn handle(
        &mut self,
        HangupCall { call_id }: HangupCall,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        tracing::info!("declining call");
        self.call_state().manager.hangup().expect("declined call");
    }
}

impl Handler<InitiateCall> for super::ClientActor {
    type Result = ();

    #[tracing::instrument(skip(self, _ctx))]
    fn handle(
        &mut self,
        InitiateCall {
            recipient_id,
            r#type,
        }: InitiateCall,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        tracing::info!("initiating call");
        let device_id = self.config.get_device_id().into();
        self.call_state()
            .manager
            .call(recipient_id.to_string(), r#type, device_id)
            .expect("initiate call");
    }
}

/// Delivers a CallMessage to a session.
#[derive(Message)]
#[rtype(result = "Result<Vec<super::SendMessageResult>, anyhow::Error>")]
struct SendCallMessage {
    content: CallMessage,
    recipient_id: i32,
    urgent: bool,
    /// The call this message belongs to, so delivery can be reported back to
    /// RingRTC. See [`SignalingMessageSent`].
    call_id: CallId,
}

/// Reports the outcome of one signaling message back to RingRTC.
///
/// RingRTC sends signaling one message at a time: it marks its queue
/// `messages_in_flight` and will not send the next message until the app
/// confirms the previous one. Miss this and the offer goes out — the far end
/// even rings — but every ICE candidate after it is stuck in the queue, so the
/// media path is never negotiated and the call dies with `EndReason::Timeout`.
///
/// The alternative is `should_assume_messages_sent = true`, which skips the
/// handshake entirely. Reporting for real is better: it lets RingRTC react to
/// a signaling message that genuinely failed to send.
#[derive(actix::Message)]
#[rtype(result = "()")]
struct SignalingMessageSent {
    call_id: CallId,
    delivered: bool,
}

impl Handler<SignalingMessageSent> for super::ClientActor {
    type Result = ();

    #[tracing::instrument(skip(self, _ctx))]
    fn handle(
        &mut self,
        SignalingMessageSent { call_id, delivered }: SignalingMessageSent,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        let manager = &mut self.call_state().manager;
        let result = if delivered {
            manager.message_sent(call_id)
        } else {
            tracing::warn!("a call signaling message failed to send");
            manager.message_send_failure(call_id)
        };
        if let Err(e) = result {
            // Usually just means the call already ended.
            tracing::warn!("could not report signaling delivery to RingRTC: {e}");
        }
    }
}

impl Handler<SendCallMessage> for super::ClientActor {
    type Result = ResponseFuture<anyhow::Result<Vec<super::SendMessageResult>>>;

    #[tracing::instrument(skip(self, ctx))]
    fn handle(
        &mut self,
        SendCallMessage {
            recipient_id,
            content,
            urgent,
            call_id,
        }: SendCallMessage,
        ctx: &mut Self::Context,
    ) -> Self::Result {
        // XXX handle urgent flag
        let storage = self.storage.as_mut().unwrap();
        let session = storage
            .fetch_session_by_recipient_id(recipient_id)
            .expect("existing session for recipient");

        // Outgoing messages should not have sender_recipient_id set
        let now = Utc::now();
        self.transient_timestamps
            .insert(now.timestamp_millis() as u64);

        let addr = ctx.address();
        Box::pin(async move {
            let sent = addr
                .send(super::DeliverMessage {
                    content,
                    online: false,
                    timestamp: now.timestamp_millis() as u64,
                    destination: session.r#type.into(),
                    for_story: false,
                })
                .await;

            // Report unconditionally, including on a mailbox error: RingRTC
            // holds every later signaling message for this call until it hears
            // about this one, so staying silent stalls the call outright.
            addr.do_send(SignalingMessageSent {
                call_id,
                delivered: matches!(&sent, Ok(Ok(_))),
            });

            sent?
        })
    }
}
