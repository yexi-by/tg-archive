use std::time::Duration;

use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types as tl;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult, sanitize_error_message};

use super::super::client_factory::{TelegramSessionHandle, run_cancellable};
use super::{
    FINISH_TAKEOUT_TIMEOUT, MAX_FLOOD_WAIT_ATTEMPTS, MAX_FLOOD_WAIT_RETRY_SECS, cancellable_sleep,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TakeoutMode {
    Active(i64),
    FallbackDirect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TakeoutReject {
    TakeoutError(String),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HistoryPageParams {
    pub(super) peer_ref: PeerRef,
    pub(super) offset_id: i32,
    pub(super) offset_date: i32,
    pub(super) limit: i32,
    pub(super) min_id: i32,
}

pub(super) trait HistoryRpcDriver: Send + Sync {
    async fn init_takeout(&self, cancel: &CancellationToken) -> AppResult<Result<i64, String>>;

    async fn finish_takeout(&self, success: bool);

    async fn get_history(
        &self,
        takeout_id: Option<i64>,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>>;

    async fn get_messages_by_ids(
        &self,
        takeout_id: Option<i64>,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>>;
}

pub(super) struct TakeoutSession {
    mode: TakeoutMode,
}

impl TakeoutSession {
    pub(super) async fn init<D: HistoryRpcDriver>(driver: &D, cancel: &CancellationToken) -> AppResult<Self> {
        match driver.init_takeout(cancel).await? {
            Ok(id) => Ok(Self {
                mode: TakeoutMode::Active(id),
            }),
            Err(reason) => {
                tracing::warn!(reason = %reason, "InitTakeoutSession unavailable; falling back to direct GetHistory");
                Ok(Self {
                    mode: TakeoutMode::FallbackDirect,
                })
            }
        }
    }

    pub(super) fn current_takeout_id(&self) -> Option<i64> {
        match self.mode {
            TakeoutMode::Active(id) => Some(id),
            TakeoutMode::FallbackDirect => None,
        }
    }

    pub(super) async fn get_history<D: HistoryRpcDriver>(
        &mut self,
        driver: &D,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<tl::enums::messages::Messages> {
        if let Some(tid) = self.current_takeout_id() {
            match driver.get_history(Some(tid), params, cancel).await? {
                Ok(msgs) => return Ok(msgs),
                Err(TakeoutReject::TakeoutError(reason)) => {
                    tracing::warn!(reason = %reason, "InvokeWithTakeout rejected; switching to direct GetHistory");
                    self.mode = TakeoutMode::FallbackDirect;
                }
            }
        }

        match driver.get_history(None, params, cancel).await? {
            Ok(msgs) => Ok(msgs),
            Err(TakeoutReject::TakeoutError(reason)) => Err(AppError::Telegram(reason)),
        }
    }

    pub(super) async fn get_messages_by_ids<D: HistoryRpcDriver>(
        &mut self,
        driver: &D,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<tl::enums::messages::Messages> {
        if let Some(tid) = self.current_takeout_id() {
            match driver
                .get_messages_by_ids(Some(tid), peer_ref, ids, cancel)
                .await?
            {
                Ok(msgs) => return Ok(msgs),
                Err(TakeoutReject::TakeoutError(reason)) => {
                    tracing::warn!(reason = %reason, "InvokeWithTakeout GetMessages rejected; switching to direct GetMessages");
                    self.mode = TakeoutMode::FallbackDirect;
                }
            }
        }

        match driver
            .get_messages_by_ids(None, peer_ref, ids, cancel)
            .await?
        {
            Ok(msgs) => Ok(msgs),
            Err(TakeoutReject::TakeoutError(reason)) => Err(AppError::Telegram(reason)),
        }
    }

    pub(super) async fn finish<D: HistoryRpcDriver>(&mut self, driver: &D, success: bool) {
        if matches!(self.mode, TakeoutMode::Active(_)) {
            driver.finish_takeout(success).await;
            self.mode = TakeoutMode::FallbackDirect;
        }
    }
}

pub(super) struct LiveTelegramDriver<'a> {
    pub(super) handle: &'a TelegramSessionHandle,
}

impl<'a> HistoryRpcDriver for LiveTelegramDriver<'a> {
    async fn init_takeout(&self, cancel: &CancellationToken) -> AppResult<Result<i64, String>> {
        let client = self.handle.client();
        // CRITICAL Layer 233 TL rule: `files` and `file_max_size` share `flags.5`.
        // Always set `files: false, file_max_size: None` so bit 5 is never serialized without an i64 payload.
        let req = tl::functions::account::InitTakeoutSession {
            contacts: false,
            message_users: true,
            message_chats: true,
            message_megagroups: true,
            message_channels: true,
            files: false,
            file_max_size: None,
        };

        let mut flood_attempts = 0usize;
        loop {
            match run_cancellable(cancel, async { Ok(client.invoke(&req).await) }).await? {
                Ok(tl::enums::account::Takeout::Takeout(t)) => return Ok(Ok(t.id)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            flood_attempts += 1;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        return Ok(Err(sanitize_error_message(&err.to_string())));
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }

    async fn finish_takeout(&self, success: bool) {
        let client = self.handle.client();
        let req = tl::functions::account::FinishTakeoutSession { success };
        let _ = tokio::time::timeout(FINISH_TAKEOUT_TIMEOUT, client.invoke(&req)).await;
    }

    async fn get_history(
        &self,
        takeout_id: Option<i64>,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
        let client = self.handle.client();
        let input_peer: tl::enums::InputPeer = params.peer_ref.into();
        let query = tl::functions::messages::GetHistory {
            peer: input_peer,
            offset_id: params.offset_id,
            offset_date: params.offset_date,
            add_offset: 0,
            limit: params.limit,
            max_id: 0,
            min_id: params.min_id,
            hash: 0,
        };

        let mut flood_attempts = 0usize;
        loop {
            let res = match takeout_id {
                Some(tid) => {
                    let wrapped = tl::functions::InvokeWithTakeout {
                        takeout_id: tid,
                        query: query.clone(),
                    };
                    run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                }
                None => run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?,
            };

            match res {
                Ok(msgs) => return Ok(Ok(msgs)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            flood_attempts += 1;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        if takeout_id.is_some() && is_takeout_rpc_error(rpc) {
                            return Ok(Err(TakeoutReject::TakeoutError(rpc.name.clone())));
                        }
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }

    async fn get_messages_by_ids(
        &self,
        takeout_id: Option<i64>,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
        let client = self.handle.client();
        let input_ids: Vec<tl::enums::InputMessage> = ids
            .iter()
            .map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id }))
            .collect();

        let mut flood_attempts = 0usize;
        loop {
            let res = if peer_ref.id.kind() == PeerKind::Channel {
                let query = tl::functions::channels::GetMessages {
                    channel: peer_ref.into(),
                    id: input_ids.clone(),
                };
                match takeout_id {
                    Some(tid) => {
                        let wrapped = tl::functions::InvokeWithTakeout {
                            takeout_id: tid,
                            query,
                        };
                        run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                    }
                    None => {
                        run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?
                    }
                }
            } else {
                let query = tl::functions::messages::GetMessages {
                    id: input_ids.clone(),
                };
                match takeout_id {
                    Some(tid) => {
                        let wrapped = tl::functions::InvokeWithTakeout {
                            takeout_id: tid,
                            query,
                        };
                        run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                    }
                    None => {
                        run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?
                    }
                }
            };

            match res {
                Ok(msgs) => return Ok(Ok(msgs)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            flood_attempts += 1;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        if takeout_id.is_some() && is_takeout_rpc_error(rpc) {
                            return Ok(Err(TakeoutReject::TakeoutError(rpc.name.clone())));
                        }
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }
}

pub(super) fn is_takeout_rpc_error(rpc: &RpcError) -> bool {
    rpc.name.starts_with("TAKEOUT_")
}
