//! 启动清理只在渠道与凭据名单有交集时才生效。
//! 这里只处理账号名称，系统凭据的枚举与删除仍归 keychain 管理。

/// UUID 形态（8-4-4-4-12 的小写十六进制）。
pub(super) fn is_uuid_like(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// 从账号名里取出渠道 id（`llm_channel_headers_` 要排在 `llm_channel_` 之前判断）。
fn channel_id_of_account(account: &str) -> Option<&str> {
    let id = account
        .strip_prefix("llm_channel_headers_")
        .or_else(|| account.strip_prefix("llm_channel_"))?;
    is_uuid_like(id).then_some(id)
}

/// 仅在设置和凭据能互相印证时，挑出渠道 id 不在 `known` 里的账号。
pub(super) fn orphan_channel_accounts<'a>(
    accounts: impl IntoIterator<Item = &'a str>,
    known: &std::collections::HashSet<&str>,
) -> Vec<&'a str> {
    if known.is_empty() {
        return Vec::new();
    }
    let mut matched = false;
    let mut orphans = Vec::new();
    for account in accounts {
        if let Some(id) = channel_id_of_account(account) {
            if known.contains(id) {
                matched = true;
            } else {
                orphans.push(account);
            }
        }
    }
    if matched {
        orphans
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const U1: &str = "27164dff-fef7-4a58-9cec-ad2cf3948bd6";
    const U2: &str = "58f95f33-e735-4259-a86e-551bff068ec3";

    #[test]
    fn orphan_channel_accounts_picks_only_unknown_uuid_channels() {
        let a1 = format!("llm_channel_{U1}");
        let h1 = format!("llm_channel_headers_{U1}");
        let a2 = format!("llm_channel_{U2}");
        let h2 = format!("llm_channel_headers_{U2}");
        let accounts = vec![
            a1.as_str(),
            h1.as_str(),
            a2.as_str(),
            h2.as_str(),
            "llm_channel_ch-1", // 非 UUID：不碰
            "llm_api_key",      // 旧版单 Key：不碰
            "jev_api_key",
            "keys:master",
        ];
        let known: HashSet<&str> = [U1].into_iter().collect();
        let orphans = orphan_channel_accounts(accounts, &known);
        assert_eq!(orphans, vec![a2.as_str(), h2.as_str()]);
    }

    #[test]
    fn orphan_channel_accounts_does_nothing_when_no_channel_is_known() {
        // 设置读失败回落默认值时 known 为空，那时「全是孤儿」是假象
        let a2 = format!("llm_channel_{U2}");
        assert!(orphan_channel_accounts([a2.as_str()], &HashSet::new()).is_empty());
    }

    #[test]
    fn unrelated_channel_list_cannot_purge_all_existing_credentials() {
        let known = HashSet::from([U1]);
        let key = format!("llm_channel_{U2}");
        let headers = format!("llm_channel_headers_{U2}");
        let unrelated = [key.as_str(), headers.as_str(), "llm_api_key", U1];
        assert!(orphan_channel_accounts(unrelated, &known).is_empty());

        // 枚举顺序不固定，最后一项也能确认当前渠道仍在使用。
        let current = format!("llm_channel_headers_{U1}");
        assert_eq!(
            orphan_channel_accounts(unrelated.into_iter().chain([current.as_str()]), &known),
            vec![key.as_str(), headers.as_str()]
        );
    }

    #[test]
    fn channel_id_of_account_requires_uuid_shape() {
        assert_eq!(
            channel_id_of_account(&format!("llm_channel_{U1}")),
            Some(U1)
        );
        assert_eq!(
            channel_id_of_account(&format!("llm_channel_headers_{U1}")),
            Some(U1)
        );
        assert_eq!(channel_id_of_account("llm_channel_"), None);
        assert_eq!(channel_id_of_account("llm_channel_ABC"), None);
        // 大写 / 少一位 / 连字符位置不对都不算
        assert_eq!(
            channel_id_of_account(&format!("llm_channel_{}", U1.to_uppercase())),
            None
        );
        assert_eq!(
            channel_id_of_account(&format!("llm_channel_{}", &U1[1..])),
            None
        );
        assert_eq!(
            channel_id_of_account("pk:27164dff-fef7-4a58-9cec-ad2cf3948bd6"),
            None
        );
    }
}
