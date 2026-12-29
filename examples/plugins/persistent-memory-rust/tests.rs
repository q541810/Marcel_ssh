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
        let mut stage = Stage::Start;
        let mut reply = step(&mut stage, input(scopes, action));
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
