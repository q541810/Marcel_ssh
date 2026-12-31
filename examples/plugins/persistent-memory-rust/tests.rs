use super::*;

fn scope(level: &str, key: &str) -> Value {
    json!({"scope":level, "key":key})
}

fn user() -> Value {
    scope("user", "")
}

fn add(target: Value, title: &str, content: &str, inject: &str) -> Value {
    json!({"action":"add","scope":target,"kind":"fact","title":title,"content":content,"inject":inject})
}

fn input(scopes: &[Value], mut action: Value) -> Value {
    action["scopes"] = json!(scopes);
    json!({
        "input":action, "settings":{}, "accountId":null,
        "grants":["provider:memory","storage.local"]
    })
}

fn step(stage: &mut Stage, message: Value) -> Value {
    let mut io = serde_json::to_vec(&message).unwrap();
    let n = io.len();
    assert!(n <= CAP);
    io.resize(CAP, 0);
    let len = exchange(stage, 1, n, &mut io).unwrap();
    serde_json::from_slice(&io[..len as usize]).unwrap()
}

// 每次操作从新实例开始，重启后也只交回已提交的存储值。
#[derive(Default)]
struct Host {
    stored: Option<String>,
    writes: usize,
}

impl Host {
    fn invoke(&mut self, scopes: &[Value], action: Value) -> Value {
        self.invoke_as(scopes, action, &[])
    }

    fn invoke_as(&mut self, scopes: &[Value], action: Value, grants: &[&str]) -> Value {
        let mut stage = Stage::Start;
        let mut message = input(scopes, action);
        message["grants"]
            .as_array_mut()
            .unwrap()
            .extend(grants.iter().map(|key| json!(key)));
        let mut reply = step(&mut stage, message);
        for _ in 0..2 {
            let Some(request) = reply.get("storage") else {
                break;
            };
            assert_eq!(request["key"], KEY);
            match request["op"].as_str().unwrap() {
                "get" => (),
                "set" => {
                    self.stored = Some(request["value"].as_str().unwrap().to_owned());
                    self.writes += 1;
                }
                _ => panic!("Unexpected operation"),
            }
            reply = step(
                &mut stage,
                json!({"storage":{"key":KEY,"value":self.stored}}),
            );
        }
        assert!(reply["result"].is_object(), "{reply}");
        reply["result"].take()
    }

    fn text(&mut self, scopes: &[Value], action: Value) -> String {
        let reply = self.invoke(scopes, action);
        reply["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_owned()
    }

    fn error(&mut self, scopes: &[Value], action: Value) -> String {
        let before = self.writes;
        let reply = self.invoke(scopes, action);
        assert_eq!(before, self.writes);
        reply["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_owned()
    }
}

fn id(text: &str) -> &str {
    text.split_once('[').unwrap().1.split_once(']').unwrap().0
}

#[test]
fn restart_search_get_update_delete_and_inject() {
    let scopes = [user()];
    let mut host = Host::default();
    let inject = json!({"action":"inject","readOnly":true});
    assert_eq!(host.text(&scopes, inject.clone()), "");
    let content = "周三 📆\r\n\"会议\"\tC:\\工作\\会议";
    let mut note = add(user(), "行程", content, "title");
    note["history"] = json!([{"message":"不存对话"}]);
    let confirmation = host.text(&scopes, note);
    let first_id = id(&confirmation);
    assert!(!confirmation.contains(content));
    assert!(!host.stored.as_ref().unwrap().contains("不存对话"));

    let mut restarted = Host {
        stored: host.stored,
        writes: 0,
    };
    let listing = restarted.text(&scopes, inject.clone());
    assert!(listing.contains("行程") && listing.contains("只带标题"));
    assert!(!listing.contains("周三"));
    let hit = restarted.text(&scopes, json!({"action":"search","query":"会议"}));
    assert_eq!(id(&hit), first_id);
    assert!(!hit.contains("周三"));
    let get = json!({"action":"get","ids":[first_id]});
    assert!(restarted.text(&scopes, get.clone()).contains(content));
    assert_eq!(restarted.writes, 0);

    let changed = restarted.text(
        &scopes,
        json!({
            "action":"update","id":first_id,"content":"改到周五","inject":"full"
        }),
    );
    assert_eq!(id(&changed), first_id);
    assert!(!changed.contains(content));
    let body = restarted.text(&scopes, inject.clone());
    assert!(body.contains("行程") && body.contains("改到周五"));
    assert!(!restarted.text(&scopes, get.clone()).contains("周三"));
    let deleted = restarted.text(
        &scopes,
        json!({"action":"delete","id":first_id,"reason":"会期结束"}),
    );
    assert_eq!(id(&deleted), first_id);
    assert_eq!(restarted.text(&scopes, inject), "");
    assert_eq!(restarted.text(&scopes, get), MISSING);
    assert_eq!(restarted.writes, 2);
}

#[test]
fn match_scope_type_and_key_for_every_operation_including_moves() {
    let mut host = Host::default();
    let group = scope("group", "hash-one");
    let machine = scope("host", "hash-one");
    let mine = [user(), group.clone(), machine.clone()];
    let other = [user(), group.clone(), scope("host", "hash-two")];
    let third = [
        user(),
        scope("group", "hash-two"),
        scope("host", "hash-three"),
    ];
    host.text(&mine, add(user(), "共享", "中文", "full"));
    host.text(&mine, add(group.clone(), "团队", "例会", "full"));
    let title = "专用";
    let saved = host.text(&mine, add(machine.clone(), title, "周四", "full"));
    let item = id(&saved);
    let inject = json!({"action":"inject","readOnly":false});
    let body = host.text(&other, inject.clone());
    assert!(body.contains("中文") && body.contains("例会"));
    assert!(!body.contains(title) && !body.contains("hash-one"));
    let search = host.text(&other, json!({"action":"search","query":"周四"}));
    assert!(!search.contains(title) && !search.contains(item));
    let get = json!({"action":"get","ids":[item]});
    assert_eq!(host.text(&other, get.clone()), MISSING);
    let update = json!({"action":"update","id":item,"scope":group});
    assert_eq!(host.error(&other, update.clone()), MISSING);
    assert_eq!(
        host.error(&other, json!({"action":"delete","id":item})),
        MISSING
    );
    host.error(&other, add(machine, title, "周五", "full"));
    host.error(&mine, json!({"action":"update","id":item,"scope":other[2]}));
    assert!(host.text(&mine, get.clone()).contains("周四"));
    assert_eq!(host.writes, 3);

    host.text(&mine, update);
    assert_eq!(host.writes, 4);
    assert!(host.text(&other, get).contains("周四"));
    let body = host.text(&third, inject);
    assert!(body.contains("中文") && !body.contains("例会") && !body.contains(title));
}

#[test]
fn same_title_is_scoped_and_rejected_updates_leave_original_untouched() {
    let mut host = Host::default();
    let group = scope("group", "opaque");
    let scopes = [user(), group.clone()];
    let note = add(user(), "偏好", "内容", "title");
    let first = host.text(&scopes, note.clone());
    assert_eq!(id(&host.error(&scopes, note)), id(&first));
    let long = "界".repeat(601);
    let second = host.text(&scopes, add(group, " 偏好 ", &long, "title"));
    let second_id = id(&second);
    let old = host.stored.clone();
    host.error(
        &scopes,
        json!({"action":"update","id":second_id,"scope":user()}),
    );
    host.error(
        &scopes,
        json!({"action":"update","id":second_id,"kind":"preference"}),
    );
    host.error(
        &scopes,
        json!({"action":"update","id":second_id,"inject":"full"}),
    );
    host.error(
        &scopes,
        json!({"action":"update","id":second_id,"content":" \n "}),
    );
    assert_eq!(host.stored, old);
    host.text(
        &scopes,
        json!({"action":"update","id":second_id,"content":"优先简报","kind":"preference"}),
    );
    assert!(host
        .text(&scopes, json!({"action":"inject"}))
        .contains("优先简报"));
}

#[test]
fn search_ranks_distinct_terms_and_only_returns_matching_titles() {
    let mut host = Host::default();
    let scopes = [user()];
    host.text(&scopes, add(user(), "A组", "Nginx 代理", "full"));
    host.text(&scopes, add(user(), "B组", "NGINX", "full"));
    host.text(&scopes, add(user(), "C组", "无关正文", "full"));
    let hits = host.text(
        &scopes,
        json!({"action":"search","query":"nginx 代理 NGINX"}),
    );
    assert!(hits.find("A组").unwrap() < hits.find("B组").unwrap());
    assert!(!hits.contains("C组") && !hits.contains("Nginx") && !hits.contains("无关正文"));
    assert!(!host
        .text(&scopes, json!({"action":"search","query":"未找到"}))
        .contains("A组"));
    host.error(&scopes, json!({"action":"search","query":"\t"}));
}

#[test]
fn never_report_a_write_until_exact_ack_or_accept_invalid_replies() {
    let request = input(&[user()], add(user(), "标题", "内容", "full"));
    let mut stage = Stage::Start;
    let read = step(&mut stage, request.clone());
    assert_eq!(read, json!({"storage":{"op":"get","key":KEY}}));
    let write = step(&mut stage, json!({"storage":{"key":KEY,"value":null}}));
    assert_eq!(write["storage"]["op"], "set");
    assert!(write.get("result").is_none());
    let ack = step(&mut stage, json!({"storage":{"key":KEY,"value":"[]"}}));
    assert!(ack["result"]["error"].is_string());

    for malformed in [
        json!({"storage":{"key":"other","value":null}}),
        json!({"storage":{"key":KEY}}),
        json!({"storage":{"key":KEY,"value":"broken"}}),
        json!({"storage":{"key":KEY,"value":{}}}),
    ] {
        step(&mut stage, request.clone());
        assert!(step(&mut stage, malformed)["result"]["error"].is_string());
    }
}

#[test]
fn refuse_history_requests_invalid_scopes_missing_grants_and_readonly_writes() {
    let mut stage = Stage::Start;
    let mut request = input(&[user()], add(user(), "标题", "正文", "full"));
    request["grants"] = json!(["provider:memory"]);
    assert!(step(&mut stage, request)["result"]["error"].is_string());
    for request in [
        input(
            &[user()],
            json!({"action":"read","conversation_id":"secret"}),
        ),
        input(
            &[user()],
            json!({"action":"delete","id":"m1","readOnly":true}),
        ),
        input(&[], json!({"action":"inject"})),
        input(&[scope("user", "hash")], json!({"action":"inject"})),
        input(&[scope("host", "")], json!({"action":"inject"})),
    ] {
        assert!(step(&mut stage, request)["result"]["error"].is_string());
    }
    assert!(exchange(&mut stage, 1, 1, &mut [0xff]).is_none());
    assert!(exchange(&mut stage, 1, 2, &mut [0]).is_none());
    assert!(exchange(&mut stage, 2, 2, &mut [b'{', b'}']).is_none());
}

#[test]
fn oversize_write_after_double_json_escaping_is_not_sent_to_storage() {
    let request = input(&[user()], add(user(), "标题", &"\"".repeat(500), "full"));
    let mut stage = Stage::Start;
    step(&mut stage, request);
    let raw = serde_json::to_vec(&json!({"storage":{"key":KEY,"value":null}})).unwrap();
    let mut small = [0; 1024];
    small[..raw.len()].copy_from_slice(&raw);
    let len = exchange(&mut stage, 1, raw.len(), &mut small).unwrap();
    let reply: Value = serde_json::from_slice(&small[..len as usize]).unwrap();
    assert!(reply["result"]["error"].as_str().unwrap().contains("容量"));
    assert!(reply.get("storage").is_none());
}

const NOW: &str = "2026-12-31T11:30:00Z";
const MANAGE: &[&str] = &["memory.manage"];
const EXTERNAL: &[&str] = &["memory.external"];
const REFLECT: &[&str] = &["memory.reflect"];

fn list(offset: usize, limit: usize) -> Value {
    json!({"action":"list","limit":limit,"offset":offset})
}

fn new_record(scope: Value, title: &str, text: &str) -> Value {
    json!({"op":"add","scope":scope,"kind":"fact","title":title,"content":text,"inject":"full","pinned":false})
}

fn batch(source: &str, ops: &[Value]) -> Value {
    json!({"action":"apply","source":source,"now":NOW,"ops":ops})
}

#[test]
fn structured_actions_need_the_matching_grant_before_storage_is_read() {
    let add = new_record(user(), "你好", "内容");
    let scopes = [user()];
    for (source, allowed) in [
        ("user", MANAGE),
        ("assistant", MANAGE),
        ("reflection", REFLECT),
        ("mcp", EXTERNAL),
    ] {
        for grants in [&[][..], MANAGE, REFLECT, EXTERNAL] {
            let mut host = Host::default();
            let reply = host.invoke_as(&scopes, batch(source, std::slice::from_ref(&add)), grants);
            if grants == allowed {
                assert_eq!(host.writes, 1);
                assert_eq!(reply["ids"].as_array().unwrap().len(), 1);
                let page = host.invoke_as(&scopes, list(0, 32), grants);
                let entry = &page["items"][0];
                assert_eq!(entry["source"], source);
                assert_eq!(entry["createdAt"], NOW);
                assert_eq!(entry["updatedAt"], NOW);
                assert_eq!(entry["version"], 1);
            } else {
                assert!(reply["error"].is_string());
                assert_eq!(host.writes, 0);
            }
        }
    }
    let mut stage = Stage::Start;
    assert!(step(&mut stage, input(&scopes, list(0, 1)))["result"]["error"].is_string());
    let mut readonly = batch("user", std::slice::from_ref(&add));
    readonly["readOnly"] = json!(true);
    for action in [
        readonly,
        batch("agent", &[add]),
        batch("user", &[]),
        list(0, 0),
        list(0, 33),
        batch(
            "user",
            &[json!({"op":"delete","id":"m1","expected_version":3})],
        ),
    ] {
        let mut message = input(&scopes, action);
        message["grants"]
            .as_array_mut()
            .unwrap()
            .push(json!("memory.manage"));
        let reply = step(&mut stage, message);
        assert!(reply["result"]["error"].is_string(), "{reply}");
        assert!(reply.get("storage").is_none());
    }
}

#[test]
fn paging_only_counts_visible_rows_and_old_entries_are_read_without_rewriting() {
    let host_a = scope("host", "host-a");
    let host_b = scope("host", "host-b");
    let scopes = [user(), host_a.clone()];
    let old = json!([{
        "id":"old-id","scope":user(),"title":"全局","content":"原始内容",
        "kind":"fact","inject":"title"
    }])
    .to_string();
    let mut host = Host {
        stored: Some(old.clone()),
        writes: 0,
    };
    let first = host.invoke_as(&scopes, list(0, 32), MANAGE);
    let item = &first["items"][0];
    assert_eq!(item["source"], "agent");
    assert_eq!(item["pinned"], false);
    assert_eq!(item["version"], 1);
    assert!(item.get("createdAt").is_none());
    assert_eq!(host.writes, 0);
    assert_eq!(host.stored.as_deref(), Some(old.as_str()));
    host.text(
        std::slice::from_ref(&host_b),
        add(host_b.clone(), "值班表", "私有正文", "full"),
    );
    host.text(&scopes, add(host_a, "行程", "周二", "title"));
    let first = host.invoke_as(&scopes, list(0, 1), MANAGE);
    assert_eq!(first["items"][0]["title"], "行程");
    assert_eq!(first["more"], true);
    let second = host.invoke_as(&scopes, list(1, 1), MANAGE);
    assert_eq!(second["items"][0], *item);
    assert_eq!(second["more"], false);
    assert_eq!(
        host.invoke_as(&scopes, list(2, 32), MANAGE),
        json!({"more":false,"items":[]})
    );
    let visible = host.invoke_as(&scopes, list(0, 32), MANAGE);
    assert!(!visible.to_string().contains("私有正文"));
    assert!(!visible.to_string().contains("host-b"));
}

#[test]
fn a_batch_commits_once_and_retrying_the_same_import_preserves_records() {
    let mut host = Host::default();
    let machine = scope("host", "opaque");
    let scopes = [user(), machine.clone()];
    let mut pinned = new_record(user(), "规则", "保留全文");
    pinned["inject"] = json!("title");
    pinned["pinned"] = json!(true);
    let copy = batch(
        "user",
        &[pinned.clone(), new_record(machine, "规则", "另一条")],
    );
    let result = host.invoke_as(&scopes, copy.clone(), MANAGE);
    let ids = result["ids"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert_eq!(host.writes, 1);
    assert!(host
        .text(&[user()], json!({"action":"inject"}))
        .contains("保留全文"));
    assert_eq!(host.invoke_as(&scopes, copy, MANAGE), result);
    assert_eq!(host.writes, 1);
    pinned["content"] = json!("同名冲突");
    let reply = host.invoke_as(&scopes, batch("user", &[pinned]), MANAGE);
    assert!(reply["error"].is_string());
    assert_eq!(host.writes, 1);
    let mut update = batch(
        "assistant",
        &[
            json!({"op":"delete","id":ids[1],"expectedVersion":1}),
            json!({"op":"update","id":ids[0],"scope":scopes[1],"pinned":false,"inject":"title","expectedVersion":1}),
        ],
    );
    update["now"] = json!("2026-12-31T11:30:01Z");
    let result = host.invoke_as(&scopes, update, MANAGE);
    assert_eq!(result, json!({"ids":[ids[1],ids[0]]}));
    assert_eq!(host.writes, 2);
    let visible = host.invoke_as(&scopes, list(0, 32), MANAGE);
    let item = &visible["items"][0];
    assert_eq!(visible["items"].as_array().unwrap().len(), 1);
    assert_eq!(item["scope"], scopes[1]);
    assert_eq!(item["inject"], "title");
    assert_eq!(item["createdAt"], NOW);
    assert_eq!(item["updatedAt"], "2026-12-31T11:30:01Z");
    assert_eq!(item["source"], "assistant");
    assert_eq!(item["version"], 2);
}

#[test]
fn stale_edits_and_out_of_scope_moves_abort_the_whole_batch() {
    let mut host = Host::default();
    let machine = scope("host", "host-a");
    let scopes = [user()];
    let first = host.text(&scopes, add(user(), "全局", "v1", "full"));
    let other = host.text(
        std::slice::from_ref(&machine),
        add(machine.clone(), "专属", "内容", "full"),
    );
    host.text(
        &scopes,
        json!({"action":"update","id":id(&first),"content":"v2"}),
    );
    let old = host.stored.clone();
    for op in [
        json!({"op":"delete","id":id(&first),"expectedVersion":1}),
        json!({"op":"update","id":id(&first),"content":"v3","expectedVersion":1}),
        json!({"op":"update","id":id(&first),"scope":machine}),
        json!({"op":"update","id":id(&other),"scope":user()}),
        json!({"op":"delete","id":id(&other),"expectedVersion":42}),
        json!({"op":"update","id":id(&first),"content":"过".repeat(601),"pinned":true}),
        json!({"op":"update","id":id(&first)}),
        new_record(machine.clone(), "专属", "其他"),
    ] {
        let result = host.invoke_as(
            &scopes,
            batch("mcp", &[new_record(user(), "临时", "不应提交"), op]),
            EXTERNAL,
        );
        assert!(result["error"].is_string(), "{result}");
        assert!(!result.to_string().contains(id(&other)));
        assert_eq!(host.stored, old);
        assert_eq!(host.writes, 3);
    }
}

#[test]
fn user_full_text_cannot_be_silently_demoted_by_reflection_or_agent() {
    let mut host = Host::default();
    let scopes = [user()];
    let result = host.invoke_as(
        &scopes,
        batch("user", &[new_record(user(), "规则", "原始")]),
        MANAGE,
    );
    let item = &result["ids"][0];
    host.error(
        &scopes,
        json!({"action":"update","id":item,"inject":"title"}),
    );
    let mut patch = json!({"op":"update","id":item,"inject":"title","expectedVersion":1});
    let result = host.invoke_as(&scopes, batch("reflection", &[patch.clone()]), REFLECT);
    assert!(result["error"].is_string());
    assert_eq!(host.writes, 1);
    patch["content"] = json!("修正");
    let result = host.invoke_as(&scopes, batch("reflection", &[patch]), REFLECT);
    assert_eq!(result["ids"], json!([item]));
    let page = host.invoke_as(&scopes, list(0, 32), REFLECT);
    assert_eq!(page["items"][0]["content"], "修正");
    assert_eq!(page["items"][0]["inject"], "full");
    assert_eq!(page["items"][0]["version"], 2);
    assert_eq!(page["items"][0]["source"], "reflection");
    host.text(
        &scopes,
        json!({"action":"update","id":item,"content":"来自助手"}),
    );
    let page = host.invoke_as(&scopes, list(0, 32), MANAGE);
    assert_eq!(page["items"][0]["version"], 3);
    assert_eq!(page["items"][0]["source"], "agent");
    assert!(page["items"][0].get("updatedAt").is_none());
}
