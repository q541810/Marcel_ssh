//! Android owns the service and permissions. Native code owns attachments,
//! terminal processes and the environment archive format.
#[cfg(target_os = "android")]
mod bindings;
mod image;
#[cfg(target_os = "android")]
mod process;
#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
mod removal;
#[cfg(target_os = "android")]
mod server;
