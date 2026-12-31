#![cfg(any(target_arch = "wasm32", test))]

#[path = "../exchange_wasm.rs"]
mod wasm;

use serde_json::{json, Value};
use std::cell::Cell;

const SHOW: u32 = 1;
const RECORD: u32 = 2;
const KEY: &str = "totals";

enum Stage {
    Start,
    Loading(Option<u64>),
    Saving(String),
    Done,
}

fn totals(storage: &Value) -> Option<(u64, u64)> {
    if storage["key"] != KEY {
        return None;
    }
    match storage.get("value")? {
        Value::Null => Some((0, 0)),
        Value::String(raw) => serde_json::from_str(raw).ok(),
        _ => None,
    }
}

// 一次订阅回调独占一个实例，只在宿主确认写入后返回完成。
impl Stage {
    fn next(self, op: u32, message: &Value) -> Option<(Self, Value)> {
        match self {
            Self::Start => {
                let input = &message["input"];
                let count = match op {
                    SHOW if input.is_string() => None,
                    RECORD if input["id"] == "text.checklist" => {
                        let n = input["arguments"]["count"].as_u64()?;
                        if n == 0 {
                            return None;
                        }
                        Some(n)
                    }
                    _ => return None,
                };
                Some((
                    Self::Loading(count),
                    json!({"storage":{"op":"get","key":KEY}}),
                ))
            }
            Self::Loading(None) if op == SHOW => {
                let (times, items) = totals(&message["storage"])?;
                Some((
                    Self::Done,
                    json!({"result":format!("已整理 {times} 次，共 {items} 项")}),
                ))
            }
            Self::Loading(Some(n)) if op == RECORD => {
                let (times, items) = totals(&message["storage"])?;
                let value =
                    serde_json::to_string(&(times.checked_add(1)?, items.checked_add(n)?)).ok()?;
                let request = json!({"storage":{"op":"set","key":KEY,"value":value}});
                Some((Self::Saving(value), request))
            }
            Self::Saving(expected)
                if op == RECORD
                    && message["storage"]["key"] == KEY
                    && message["storage"]["value"] == expected =>
            {
                Some((Self::Done, json!({"result":{}})))
            }
            _ => None,
        }
    }
}

fn step(op: u32, message: &Value) -> Option<Value> {
    thread_local! {
        static STATE: Cell<Stage> = const { Cell::new(Stage::Start) };
    }
    STATE.with(|state| {
        let (next, reply) = state.replace(Stage::Done).next(op, message)?;
        state.set(next);
        Some(reply)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_only_numbers_and_waits_for_storage() {
        let mut current = json!({"storage":{"key":KEY,"value":null}});
        for (n, want) in [(2, "[1,2]"), (5, "[2,7]")] {
            let event = json!({"input":{"id":"text.checklist","arguments":{"count":n}}});
            let (loading, get) = Stage::Start.next(RECORD, &event).unwrap();
            assert_eq!(get, json!({"storage":{"op":"get","key":KEY}}));
            let (saving, set) = loading.next(RECORD, &current).unwrap();
            assert_eq!(set, json!({"storage":{"op":"set","key":KEY,"value":want}}));
            current["storage"]["value"] = json!(want);
            let (done, result) = saving.next(RECORD, &current).unwrap();
            assert_eq!(result, json!({"result":{}}));
            assert!(done.next(RECORD, &event).is_none());
        }
        let (read, _) = Stage::Start.next(SHOW, &json!({"input":""})).unwrap();
        let (_, result) = read.next(SHOW, &current).unwrap();
        assert_eq!(result, json!({"result":"已整理 2 次，共 7 项"}));
    }

    #[test]
    fn invalid_input_or_bad_data_never_updates_the_counter() {
        for n in [json!(0), json!(-1), json!("3"), Value::Null] {
            let invalid = json!({"input":{"id":"text.checklist","arguments":{"count":n}}});
            assert!(Stage::Start.next(RECORD, &invalid).is_none());
        }
        let invalid = json!({"storage":{"key":KEY,"value":"broken"}});
        assert!(Stage::Loading(Some(1)).next(RECORD, &invalid).is_none());
        assert!(Stage::Saving("[1,2]".into())
            .next(RECORD, &invalid)
            .is_none());
    }
}
