//! Exposes the desktop gateway and its Cursor and External API runtime state.
mod desktop;

pub use desktop::{
    CursorStatus, CursorWindow, DesktopGateway, ExternalApiState, RemoteSshHost,
    RemoteSshRemoveResult, RemoteSshStatus,
};
