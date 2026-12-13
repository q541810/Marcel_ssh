//! Android owns the service and permissions. Native code owns attachments,
//! terminal processes and the environment archive format.
#[cfg(target_os = "android")]
mod bindings;
mod image;
#[cfg(target_os = "android")]
mod process;
#[cfg(target_os = "android")]
mod server;
