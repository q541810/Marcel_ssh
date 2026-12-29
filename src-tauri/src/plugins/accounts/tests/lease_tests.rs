//! 两个独立 Registry 共用磁盘目录与测试密钥链，各自持有不同的连接、异步锁和运行票据。
use std::time::Duration;

use super::*;

fn leases(m: &PluginManager) -> usize {
    m.registry
        .with_db(|db| {
            Ok(
                db.query_row("SELECT count(*) FROM plugin_account_refresh", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .unwrap()
}

fn succeed(reply: TokenResponse, access: &str) {
    reply
        .send((
            StatusCode::OK,
            json!({
                "access_token":access, "refresh_token":"rotated-refresh", "expires_in":3600
            })
            .to_string(),
        ))
        .unwrap()
}

async fn blocked(m: &PluginManager, account: &Installed, provider: &mut Provider) {
    let waiting = read(m, account);
    let error = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = waiting => result.unwrap().unwrap_err(),
            duplicate = provider.requests.recv() => {
                // 若发出第二次请求，真实服务会先让重复使用的一次性令牌失效。
                let (_, reply) = duplicate.unwrap();
                let _ = reply.send((StatusCode::BAD_REQUEST, json!({"error":"invalid_grant"}).to_string()));
                panic!("第二个管理器重复发送了同一账号的一次性刷新令牌");
            }
        }
    }).await.unwrap();
    assert!(matches!(error, PluginError::Runtime(message) if message.contains("正在刷新")));
    assert!(provider.requests.try_recv().is_err());
}

#[tokio::test]
async fn a_second_registry_cannot_consume_the_same_refresh_even_after_cancellation() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let second = PluginManager::new(dir.path());
    let item = install(&first, Some(&provider.base), "1.0.0").await;
    let account = login(&first, &item, Some(REFRESH));
    let inflight = read(&first, &account);
    let reply = provider.next(REFRESH).await;
    assert_eq!(leases(&second), 1);
    blocked(&second, &account, &mut provider).await;

    let lane = first.registry.refreshes.0.lock()[active(&account)]
        .upgrade()
        .unwrap();
    inflight.abort();
    assert!(inflight.await.is_err());
    blocked(&second, &account, &mut provider).await;
    succeed(reply, "first-rotated");
    let _saved = tokio::time::timeout(Duration::from_secs(5), lane.lock_owned())
        .await
        .unwrap();
    assert_eq!(leases(&second), 0);
    assert_eq!(
        key(&second, &account).await.unwrap().as_str(),
        "first-rotated"
    );
    change(&second, &account, Change::Remove).await;
}

#[tokio::test]
async fn an_expired_owner_cannot_clear_a_successor_with_a_late_invalid_grant() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let second = PluginManager::new(dir.path());
    let item = install(&first, Some(&provider.base), "1.0.0").await;
    let account = login(&first, &item, Some(REFRESH));
    let old = read(&first, &account);
    let old_reply = provider.next(REFRESH).await;
    // 等价于持有者异常退出超过有效期。再模拟已经失去所有权的请求迟到。
    second
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_account_refresh SET expires_at=unixepoch()-1",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let replacement = read(&second, &account);
    let new_reply = provider.next(REFRESH).await;
    old_reply
        .send((
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid_grant"}).to_string(),
        ))
        .unwrap();
    assert!(matches!(old.await.unwrap(), Err(PluginError::Conflict)));
    assert_eq!(leases(&first), 1);
    assert_eq!(slots(&first).len(), 2);
    succeed(new_reply, "new-owner");
    assert_eq!(replacement.await.unwrap().unwrap().as_str(), "new-owner");
    assert_eq!(key(&first, &account).await.unwrap().as_str(), "new-owner");
    assert_eq!(leases(&first), 0);
    change(&first, &account, Change::Remove).await;
}

#[tokio::test]
async fn switching_allows_another_accounts_refresh_and_deleting_revokes_only_its_owner() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let second = PluginManager::new(dir.path());
    let item = install(&first, Some(&provider.base), "1.0.0").await;
    let a = login(&first, &item, Some(REFRESH));
    let pending_a = read(&first, &a);
    let reply_a = provider.next(REFRESH).await;
    let b = second
        .registry
        .edit_account(
            ID,
            &a.revision,
            second.execution.start(request(), None).unwrap(),
            AccountEdit::Login {
                label: "另一个".into(),
                tokens: Tokens {
                    access: Zeroizing::new("second-access".into()),
                    refresh: Some(Zeroizing::new("second-refresh".into())),
                    expires_at: Some(1),
                },
            },
        )
        .unwrap();
    let pending_b = read(&second, &b);
    let reply_b = provider.next("second-refresh").await;
    assert_eq!(leases(&first), 2);
    let back = edit(
        &second,
        &b,
        ServiceChange::SelectAccount {
            account_id: active(&a).into(),
        },
    )
    .await
    .unwrap();
    blocked(&second, &back, &mut provider).await;
    let remaining = edit(
        &first,
        &back,
        ServiceChange::RemoveAccount {
            account_id: active(&b).into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(leases(&second), 1);
    succeed(reply_b, "deleted");
    assert!(matches!(
        pending_b.await.unwrap(),
        Err(PluginError::Conflict)
    ));
    succeed(reply_a, "still-valid");
    assert!(matches!(
        pending_a.await.unwrap(),
        Err(PluginError::Conflict)
    ));
    assert_eq!(leases(&second), 0);
    assert_eq!(
        key(&second, &remaining).await.unwrap().as_str(),
        "still-valid"
    );
    change(&first, &remaining, Change::Remove).await;
}
