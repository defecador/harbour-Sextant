use crate::worker::{
    ClientActor,
    client::{AnswerCall, HangupCall, InitiateCall},
};
use actix::Addr;
use qmetaobject::prelude::*;
use ringrtc::{
    common::{CallId, CallMediaType},
    native::CallState,
};

/// Call progress as QML sees it, exposed as `calls.callStatus`.
///
/// Kept as plain integers rather than a registered enum because `Calls` is
/// handed to QML as a context property, which has no type to attach an enum to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallStatus {
    Idle = 0,
    Ringing = 1,
    Connecting = 2,
    Connected = 3,
    Ended = 4,
}

#[derive(QObject)]
pub struct Calls {
    base: qt_base_class!(trait QObject),

    client: Option<Addr<ClientActor>>,

    // XXX We could gather all these fields in an optional/enumed struct,
    //     and use getters instead.  Would make it less error-prone
    // 0 - audio, 1 - video
    call_type: qt_property!(i32; NOTIFY ringing_changed ALIAS callType),
    call_id: Option<CallId>,
    // 0 - outgoing, 1 - incoming
    direction: qt_property!(i32; NOTIFY ringing_changed),

    // Recipient id that's currently calling
    ringing_recipient_id: qt_property!(i32; NOTIFY ringing_changed ALIAS ringingRecipientId),

    /// How far along the call is, for the UI to render.
    ///
    /// Matches [`CallStatus`]: 0 idle, 1 ringing, 2 connecting, 3 connected,
    /// 4 ended. Without this the ringing dialog has no way to tell a call that
    /// is still ringing from one that has been answered, and would keep playing
    /// the ringtone through the conversation.
    call_status: qt_property!(i32; NOTIFY call_status_changed ALIAS callStatus),

    ringing_changed: qt_signal!(),
    call_status_changed: qt_signal!(),
    hungup: qt_signal!(),

    answer: qt_method!(fn(&self)),
    hangup: qt_method!(fn(&self)),
    call: qt_method!(fn(&self, recipient_id: i32, video: bool)),
}

impl Calls {
    pub fn new() -> Calls {
        Calls {
            base: Default::default(),
            client: None,

            call_type: -1,
            call_id: None,
            ringing_recipient_id: -1,
            direction: -1,
            call_status: CallStatus::Idle as i32,

            ringing_changed: Default::default(),
            call_status_changed: Default::default(),
            hungup: Default::default(),
            answer: Default::default(),
            hangup: Default::default(),
            call: Default::default(),
        }
    }

    fn client(&self) -> Addr<ClientActor> {
        self.client.clone().unwrap()
    }

    pub fn set_client(&mut self, client: Addr<ClientActor>) {
        self.client = Some(client);
    }

    pub fn handle_state(&mut self, remote_peer_id: i32, call_id: CallId, state: CallState) {
        use ringrtc::native::EndReason;
        match state {
            CallState::Incoming(incoming) => {
                self.ringing_recipient_id = remote_peer_id;
                self.call_id = Some(call_id);
                self.call_type = match incoming {
                    CallMediaType::Audio => 0,
                    CallMediaType::Video => 1,
                };
                self.direction = 1;
                self.set_status(CallStatus::Ringing);
                self.ringing_changed();
            }
            CallState::Outgoing(outgoing) => {
                self.ringing_recipient_id = remote_peer_id;
                self.call_id = Some(call_id);
                self.call_type = match outgoing {
                    CallMediaType::Audio => 0,
                    CallMediaType::Video => 1,
                };
                self.direction = 0;
                self.set_status(CallStatus::Ringing);
                self.ringing_changed();
            }
            CallState::Ended(reason) => {
                // We probably don't have to care about the reason in the UI,
                // and instead pull it out of the database when it needs rendering.
                match reason {
                    EndReason::LocalHangup
                    | EndReason::RemoteHangup
                    | EndReason::RemoteHangupNeedPermission
                    | EndReason::Declined
                    | EndReason::Busy
                    | EndReason::Glare
                    | EndReason::ReCall
                    | EndReason::ReceivedOfferExpired { age: _ }
                    | EndReason::ReceivedOfferWhileActive
                    | EndReason::ReceivedOfferWithGlare
                    | EndReason::SignalingFailure
                    | EndReason::GlareFailure
                    | EndReason::ConnectionFailure
                    | EndReason::InternalFailure
                    | EndReason::Timeout
                    | EndReason::AcceptedOnAnotherDevice
                    | EndReason::DeclinedOnAnotherDevice
                    | EndReason::BusyOnAnotherDevice => {
                        tracing::warn!("Call ended, unprocessed reason: {:?}", reason);
                    }
                }
                self.ringing_recipient_id = -1;
                self.call_id = None;
                self.direction = -1;
                self.set_status(CallStatus::Ended);

                self.ringing_changed();
                self.hungup();
            }
            // Progress updates for a call that is already on screen. They carry
            // no new peer or media information, so only the status moves — the
            // dialog uses it to stop the ringtone once the call is answered.
            CallState::Ringing => self.set_status(CallStatus::Ringing),
            CallState::Connecting => self.set_status(CallStatus::Connecting),
            CallState::Connected => self.set_status(CallStatus::Connected),
            CallState::Concluded => self.set_status(CallStatus::Ended),
        }
    }

    fn set_status(&mut self, status: CallStatus) {
        if self.call_status != status as i32 {
            self.call_status = status as i32;
            self.call_status_changed();
        }
    }

    pub fn call(&self, recipient_id: i32, video: bool) {
        self.client().do_send(InitiateCall {
            recipient_id,
            r#type: if video {
                CallMediaType::Video
            } else {
                CallMediaType::Audio
            },
        });
    }

    pub fn answer(&self) {
        let Some(call_id) = self.call_id else {
            tracing::error!("No call_id to answer");
            return;
        };
        self.client().do_send(AnswerCall { call_id });
    }

    pub fn hangup(&self) {
        let Some(call_id) = self.call_id else {
            tracing::error!("No call_id to hangup");
            return;
        };
        self.client().do_send(HangupCall { call_id });
    }
}
