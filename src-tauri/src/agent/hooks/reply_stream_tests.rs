use super::*;

fn stream(capacity: usize) -> ReplyStream {
    ReplyStream {
        hooks: PluginHooks::default(),
        capacity,
        attempt: 1,
        stages: vec![],
        state: BatchState::default(),
    }
}

#[test]
fn split_accounts_for_json_and_utf8_and_never_slices_a_character() {
    let body = "汉😀\n\u{0001}\u{0008}\r\t\"\\x";
    for budget in 0..=80 {
        let n = prefix_len(body, budget);
        assert!(json!(&body[..n]).to_string().len() - 2 <= budget);
        if let Some(ch) = body[n..].chars().next() {
            assert!(json!(&body[..n + ch.len_utf8()]).to_string().len() - 2 > budget);
        }
    }
}

#[test]
fn tiny_chunks_share_a_window_and_the_last_token_stays_private_until_complete() {
    let mut stream = stream(4096);
    for _ in 0..8 {
        stream.push("小");
    }
    assert!(stream.deadline().is_none());
    stream.push("小小小");
    let first = stream.deadline().unwrap();
    for _ in 0..64 {
        stream.push("小");
    }
    stream.push("。sk-par");
    stream.push("tial123");
    assert_eq!(stream.deadline(), Some(first));
    assert_eq!(
        &stream.state.original[stream.state.boundary..],
        "sk-partial123"
    );
    stream.retry();
    assert_eq!(stream.attempt, 2);
    assert_eq!(stream.state.index, 0);
    assert!(stream.state.original.is_empty());
    assert!(stream.deadline().is_none());
}

#[tokio::test]
async fn reply_stream_waits_for_visible_text_and_drops_empty_attempts_without_emitting() {
    let (_stop, mut cancel) = watch::channel(false);
    let mut stream = Box::new(stream(4096));
    let padding = " \t\n\u{3000}".repeat(MIN_BATCH);
    stream.push(&padding);
    assert!(stream.deadline().is_none());
    // 即使外部主动要求刷出也不能把纯空白交给插件。这里没有可用的插件，
    // 如果进入 deliver，测试就会失败。
    assert!(stream
        .flush(&mut cancel, |_| panic!("空白首批不应显示"))
        .await
        .is_ok());
    assert_eq!(stream.state.index, 0);
    stream.retry();
    assert_eq!(stream.attempt, 2);
    assert!(stream.state.original.is_empty());
    stream.push(&padding);
    let mut reply = LlmMessage::assistant(format!("<think>隐藏</think>{padding}"));
    assert!(stream
        .finish(&mut reply, &mut cancel, |_| panic!("空回复不应显示"))
        .await
        .is_ok());
    assert!(reply.content.is_empty());
}

#[test]
fn reply_stream_preserves_indentation_until_the_first_complete_word() {
    let mut stream = stream(4096);
    let indent = " ".repeat(MIN_BATCH);
    stream.push(&indent);
    stream.push("partial");
    assert!(stream.deadline().is_none(), "单词还没有到边界");
    stream.push(" word ");
    assert!(stream.deadline().is_some());
    assert_eq!(
        &stream.state.original[..stream.state.boundary],
        format!("{indent}partial word ")
    );
    stream.retry();
    stream.push(&indent);
    assert!(stream.deadline().is_none());
    stream.push("中文");
    assert!(stream.deadline().is_some());
}

#[test]
fn reply_stream_limits_total_growth_before_emitting_and_resets_on_retry() {
    // 小缓冲区拆成短片，末个插件每片都加一段大文字。单片各自合法，
    // 超出累计预算的那一片必须同时对界面和历史不可见。
    let mut stream = stream(MIN_BATCH);
    let mut shown = String::new();
    let part = "x".repeat(MIN_BATCH + MAX_BUFFER_BYTES / 4);
    for _ in 0..4 {
        assert!(stream
            .state
            .commit(MIN_BATCH, part.clone(), &mut |text| shown.push_str(&text))
            .is_ok());
    }
    assert_eq!(shown.len(), MAX_BUFFER_BYTES + 4 * MIN_BATCH);
    assert!(matches!(
        stream
            .state
            .commit(0, "!".into(), &mut |_| panic!("超预算不应送到界面")),
        Err(LoopOutcome::Failed { .. })
    ));
    assert_eq!(stream.state.output, shown);
    assert_eq!(stream.state.index, 4);
    assert_eq!(stream.state.consumed, 4 * MIN_BATCH);
    stream.retry();
    assert!(stream
        .state
        .commit(MIN_BATCH, part.clone(), &mut |_| {})
        .is_ok());
    assert_eq!(stream.state.output, part);
}

#[test]
fn reply_stream_preserves_long_unmodified_text_even_over_the_buffer_budget() {
    let mut state = BatchState::default();
    let mut shown = String::new();
    let part = "原样".repeat(MAX_BUFFER_BYTES / 12);
    for _ in 0..3 {
        assert!(state
            .commit(part.len(), part.clone(), &mut |text| shown.push_str(&text))
            .is_ok());
    }
    assert!(shown.len() > MAX_BUFFER_BYTES);
    assert_eq!(shown, part.repeat(3));
    assert_eq!(state.output, shown);
}

#[test]
fn continuous_cjk_and_embedded_user_info_keep_their_own_boundaries() {
    let mut stream = stream(4096);
    stream.push("这是很长一段没有标点的连续文字postgres://");
    let prefix = stream.state.boundary;
    assert!(stream.deadline().is_some());
    stream.push("临时用户");
    assert_eq!(stream.state.boundary, prefix);
    stream.push(":test-only@example.invalid/");
    assert!(!visible::shareable(&stream.state.original));
}

#[test]
fn a_field_name_is_not_rewritten_before_its_value_is_known() {
    for field in ["password ", "OPENAI_API_KEY\t", "access-token\"  "] {
        let input = format!("正常正文 {field}");
        assert_eq!(&input[..before_private_field(&input)], "正常正文 ");
    }
    for input in ["正常正文", "access note ", "password\n"] {
        assert_eq!(before_private_field(input), input.len());
    }
}

#[test]
fn long_plugin_text_filters_split_tags_without_recursing_over_the_whole_buffer() {
    let text = "一<think>不要公开</think>".repeat(4_096);
    let mut stage = ThinkingFilterState::default();
    assert_eq!(public_delta(&text, &mut stage), "一".repeat(4_096));
    assert_eq!(public_delta("后文<th", &mut stage), "后文");
    assert_eq!(public_delta("ink>内部</think>！", &mut stage), "！");
}
