//! Owns filesystem plugin discovery, sandboxed workers, and plugin providers.
mod asset;
mod builtin;
mod catalog;
mod data;
mod definition;
mod descriptor;
mod installation;
mod manifest;
mod oauth_callback;
mod origin;
mod protocol;
mod registry;
mod runtime;
mod state;
mod wire;
mod worker;

pub use descriptor::{
    parse_model_id, AddMethodDefinition, FormFieldDefinition, ImportDefinition, PluginDescriptor,
    PluginModelDescriptor, PluginProviderDescriptor, PluginResourceDescriptor, PluginResourceView,
    ResourceActionDefinition, ADAPTER_ID_PREFIX, FORM_ADD_METHOD, FORM_FIELD_SECRET,
    SNAPSHOT_CATALOG,
};
pub use registry::{
    FormSubmitResponse, ImportResponse, OAuthBeginResponse, OAuthPollResponse, PluginRegistry,
};
pub use runtime::{PluginRuntime, PluginRuntimePhase, PluginRuntimeState, PluginRuntimeStatus};
pub use state::ResourceState;

/// Windows 下阻止 Deno 子进程弹出控制台窗口(CREATE_NO_WINDOW)。
#[cfg(windows)]
fn detach_console(command: &mut tokio::process::Command) {
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn detach_console(_command: &mut tokio::process::Command) {}
