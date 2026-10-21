//! Username- and phone-number-resolution subactor.
//!
//! Resolves a Signal username or a `signal.me` username link to an ACI, using
//! the *unidentified* websocket (lookups don't require authentication), or a
//! phone number to an ACI/PNI over CDSI, which does need the *identified*
//! websocket (borrowed from the [`ClientActor`]) for its credentials. Either
//! way, the result goes onto the observer bus as a [`UsernameLookup`] payload
//! keyed on the submitted query string. A [`crate::model::create_conversation`]
//! model observes `Interest::on::<UsernameLookup>()` and reacts.
//!
//! Both the bare-username (`johndoe.99`) and username-link
//! (`https://signal.me/#eu/<payload>` or bare payload) forms are supported, per
//! the `libsignal-service-rs` `usernames` example. The legacy `sgnl://` link
//! scheme is intentionally *not* handled — Signal-Android's `UsernameUtil.kt`
//! no longer accepts it either.
//!
//! Mirrors [`crate::worker::profile_refresh::ProfileUpdater`]'s lightweight
//! unidentified-socket pattern: the WS is opened lazily per lookup and carries
//! no liveness bookkeeping of its own. Reconnecting/keepalive is the WS
//! transport's responsibility; if a longer-lived connection is needed later
//! (e.g. sharing one with `ProfileUpdater`), that's a follow-up.

use std::sync::Arc;
use std::time::Duration;

use actix::prelude::*;
use libsignal_service::{
    configuration::SignalServers,
    prelude::*,
    protocol::{ServiceId, Username},
    websocket::{SignalWebSocket, Unidentified},
};

use crate::config::SignalConfig;
use crate::gui::StorageReady;
use crate::model::username_lookup::{UsernameLookup, UsernameLookupResult};
use crate::store::{Storage, TrustLevel};
use crate::worker::client::{ClientActor, GetIdentifiedWebsocket};

/// Resolve a username or `signal.me` username link to an ACI.
///
/// The actor emits a [`UsernameLookup`] event keyed on this string regardless
/// of outcome (resolved / not found / failed), so the subscribing model can
/// drive all three states from one observer channel.
#[derive(actix::Message)]
#[rtype(result = "()")]
pub struct ResolveUsername(pub String);

/// Resolve a phone number, as typed, to an ACI (or, failing that, a PNI).
/// Numbers without a `+` country prefix are read as being in our own
/// number's country. Emits a [`UsernameLookup`] keyed on this string, exactly
/// like [`ResolveUsername`].
#[derive(actix::Message)]
#[rtype(result = "()")]
pub struct ResolvePhoneNumber(pub String);

/// How long a phone-number lookup waits for the identified websocket to come
/// up before giving up, so the UI's spinner can't run forever while offline.
const IDENTIFIED_WS_TIMEOUT: Duration = Duration::from_secs(20);

pub struct UsernameResolver {
    storage: Option<Storage>,
    signal_server: SignalServers,
    config: Arc<SignalConfig>,
    client: Addr<ClientActor>,
}

impl UsernameResolver {
    pub fn new(config: Arc<SignalConfig>, client: Addr<ClientActor>) -> Self {
        Self {
            storage: None,
            signal_server: config.get_signal_server(),
            config,
            client,
        }
    }

    // XXX The four helpers below are duplicated from ProfileUpdater / ClientActor.
    // See `whisperfish/src/worker/profile_refresh.rs`:204 (XXX comment) and
    // `client.rs:613`. Extracting a shared `UnidentifiedSocket` helper is a
    // follow-up that naturally falls out of the ongoing ClientActor split.
    fn user_agent(&self) -> String {
        crate::user_agent()
    }

    fn unauthenticated_service(&self) -> PushService {
        PushService::new(self.signal_server, None, self.user_agent())
    }

    fn unidentified_websocket(
        &self,
    ) -> impl Future<Output = Result<SignalWebSocket<Unidentified>, ServiceError>> + use<> {
        let mut u_service = self.unauthenticated_service();
        async move {
            u_service
                .ws("/v1/websocket/", "/v1/keepalive", &[], None)
                .await
        }
    }
}

impl actix::Actor for UsernameResolver {
    type Context = actix::Context<Self>;
}

impl Handler<StorageReady> for UsernameResolver {
    type Result = ();

    fn handle(
        &mut self,
        StorageReady { storage }: StorageReady,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        if self.storage.is_some() {
            tracing::error!(
                "StorageReady dispatched twice; ignoring duplicate for UsernameResolverActor"
            );
            return;
        }
        self.storage = Some(storage);
        tracing::trace!("UsernameResolverActor has registered storage");
    }
}

impl Handler<ResolveUsername> for UsernameResolver {
    type Result = ResponseActFuture<Self, ()>;

    fn handle(
        &mut self,
        ResolveUsername(query): ResolveUsername,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        if self.storage.is_none() {
            // Lookups can arrive during the narrow boot window before
            // `StorageReady` is dispatched, exactly like `SessionMethods`.
            // We can't emit an observer event without storage, so drop; the
            // model's `busy` flag will clear on the next user retry.
            tracing::warn!(%query, "ResolveUsername dropped: storage not ready");
            return Box::pin(async {}.into_actor(self));
        }
        let storage = self.storage.clone().expect("storage set above");

        let ws_fut = self.unidentified_websocket();
        Box::pin(
            async move {
                let result = resolve(ws_fut, &query).await;
                persist_and_emit(&storage, query.clone(), result).await
            }
            .into_actor(self),
        )
    }
}

impl Handler<ResolvePhoneNumber> for UsernameResolver {
    type Result = ResponseActFuture<Self, ()>;

    fn handle(
        &mut self,
        ResolvePhoneNumber(query): ResolvePhoneNumber,
        _ctx: &mut Self::Context,
    ) -> Self::Result {
        let Some(storage) = self.storage.clone() else {
            // Same boot-window race as `ResolveUsername`.
            tracing::warn!("ResolvePhoneNumber dropped: storage not ready");
            return Box::pin(async {}.into_actor(self));
        };

        let region = self.config.get_tel().and_then(|tel| tel.country().id());
        let client = self.client.clone();
        Box::pin(
            async move {
                let result = match phonenumber::parse(region, &query) {
                    Ok(number) if phonenumber::is_valid(&number) => {
                        resolve_phone_number(&storage, client, number).await
                    }
                    _ => {
                        tracing::info!("phone number lookup: not a valid phone number");
                        UsernameLookupResult::Failed(
                            "whisperfish-phone-number-invalid".into(),
                        )
                    }
                };
                emit_lookup(&storage, &query, result);
            }
            .into_actor(self),
        )
    }
}

/// Looks the number up over CDSI and, on a hit, records the recipient with
/// both the number and the service ID the server gave us.
async fn resolve_phone_number(
    storage: &Storage,
    client: Addr<ClientActor>,
    number: phonenumber::PhoneNumber,
) -> UsernameLookupResult {
    let ws = match tokio::time::timeout(IDENTIFIED_WS_TIMEOUT, client.send(GetIdentifiedWebsocket))
        .await
    {
        Ok(Ok(Ok(ws))) => ws,
        Ok(Ok(Err(e))) => {
            tracing::warn!(error=%e, "phone number lookup: websocket setup failed");
            return generic_failure();
        }
        Ok(Err(e)) => {
            tracing::warn!(error=%e, "phone number lookup: client actor unavailable");
            return generic_failure();
        }
        Err(_) => {
            tracing::warn!("phone number lookup: timed out waiting for the websocket");
            return generic_failure();
        }
    };

    // `discover_contact_by_phone_number` needs `&mut`, but the websocket is a
    // cheap handle onto the shared connection.
    let mut ws = ws;
    let service_id = match ws.discover_contact_by_phone_number(&number).await {
        Ok(Some(service_id)) => service_id,
        Ok(None) => {
            tracing::info!("phone number lookup: not registered");
            return UsernameLookupResult::NotFound;
        }
        Err(e) => {
            tracing::warn!(error=%e, "phone number lookup failed");
            return generic_failure();
        }
    };
    tracing::info!(
        service_id = %service_id.service_id_string(),
        "phone number lookup: resolved"
    );

    let (aci, pni) = match service_id {
        ServiceId::Aci(aci) => (Some(aci), None),
        ServiceId::Pni(pni) => (None, Some(pni)),
    };
    // CDSI is Signal's own directory, so the number<->account binding is as
    // trustworthy as it gets; Certain lets it merge with an existing row.
    storage.merge_and_fetch_recipient(Some(number.clone()), aci, pni, TrustLevel::Certain);
    // New recipients start out unregistered, which blocks sending to them.
    storage.mark_recipient_registered(service_id, true);

    UsernameLookupResult::Resolved {
        service_id,
        name: number.format().mode(phonenumber::Mode::International).to_string(),
    }
}

/// Drives the network classification + lookup. Kept free of actor state so it
/// reads as a straight port of the `libsignal-service-rs` `usernames` example.
async fn resolve(
    ws_fut: impl Future<Output = Result<SignalWebSocket<Unidentified>, ServiceError>>,
    query: &str,
) -> UsernameLookupResult {
    let mut ws = match ws_fut.await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::warn!(%query, error=%e, "username lookup: websocket setup failed");
            return generic_failure();
        }
    };

    tracing::info!(%query, "username lookup: classified query");

    let username = if let Ok(u) = Username::new(query) {
        tracing::info!(%query, username=%u, "username lookup: bare-username path");
        u
    } else {
        let Ok(query) = url::Url::parse(query) else {
            tracing::info!(%query, "username lookup: not a username or link");
            return generic_failure();
        };
        tracing::info!(%query, "username lookup: link path");
        match ws.look_up_username_link(&query).await {
            Ok(Some(u)) => {
                tracing::info!(%query, "username lookup: link decrypted");
                u
            }
            Ok(None) => {
                tracing::info!(%query, "username lookup: link not found");
                return UsernameLookupResult::NotFound;
            }
            Err(e) => {
                tracing::warn!(%query, error=%e, "username lookup: link fetch failed");
                return generic_failure();
            }
        }
    };

    match ws.look_up_username(&username).await {
        Ok(Some(aci)) => {
            tracing::info!(%query, aci = %aci.service_id_string(), "username lookup: resolved");
            UsernameLookupResult::Resolved {
                service_id: aci.into(),
                name: username.to_string(),
            }
        }
        Ok(None) => {
            tracing::info!(%query, "username lookup: hash not found");
            UsernameLookupResult::NotFound
        }
        Err(e) => {
            tracing::warn!(%query, error=%e, "username hash lookup failed");
            generic_failure()
        }
    }
}

/// Sanitized failure string. The detailed `ServiceError` is logged at the
/// call site; we never hand protocol internals to QML.
fn generic_failure() -> UsernameLookupResult {
    UsernameLookupResult::Failed("whisperfish-username-lookup-failed".into())
}

/// On success, ensure a recipient exists for the ACI and stash the decrypted
/// username (if any) on it; then publish the lookup outcome regardless of
/// variant, so the subscribing model drives all three states.
async fn persist_and_emit(storage: &Storage, query: String, result: UsernameLookupResult) {
    if let UsernameLookupResult::Resolved { service_id, name } = &result {
        let recipient = storage.fetch_or_insert_recipient_by_address(service_id);
        storage.set_recipient_username(recipient.id, name.as_str());
        // New recipients start out unregistered, which blocks sending to them.
        storage.mark_recipient_registered(*service_id, true);
    }
    emit_lookup(storage, &query, result);
}

fn emit_lookup(storage: &Storage, query: &str, result: UsernameLookupResult) {
    storage.observe_event(
        UsernameLookup::primary_key(query),
        vec![],
        UsernameLookup {
            query: query.to_string(),
            result,
        },
    );
}
