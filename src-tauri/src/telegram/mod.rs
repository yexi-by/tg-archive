pub mod tdata_bridge;

pub use tdata_bridge::{
    PasscodeVault, TELEGRAM_DESKTOP_API_ID, TdataAccountSession, TdataInspection,
    bridge_account_to_session, inspect_tdata, load_account_session, load_tdata_sessions,
};
