//! 渠道事务与机密同步使用同一存取口。测试注入内存实现，不接触系统凭据。
use super::keychain::{self, SecretSlot};
use crate::error::AppError;

pub trait SecretStore: Send + Sync {
    fn get(&self, slot: &SecretSlot) -> Result<Option<String>, AppError>;
    fn set(&self, slot: &SecretSlot, secret: &str) -> Result<(), AppError>;
    /// 不存在也算成功。
    fn delete(&self, slot: &SecretSlot) -> Result<(), AppError>;
}

/// 系统密钥链（桌面）/ Android Keystore。
pub struct KeychainSecrets;

impl SecretStore for KeychainSecrets {
    fn get(&self, slot: &SecretSlot) -> Result<Option<String>, AppError> {
        keychain::get(slot)
    }
    fn set(&self, slot: &SecretSlot, secret: &str) -> Result<(), AppError> {
        keychain::set(slot, secret)
    }
    fn delete(&self, slot: &SecretSlot) -> Result<(), AppError> {
        keychain::delete(slot)
    }
}
