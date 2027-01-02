//! 官方模块也是普通能力的调用方和提供方。这里只登记宿主自己的业务入口；
//! 插件之间声明的能力不需要登记，原生实现也没有访问安装包、账号或文件的句柄。
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::OnceCell;

use super::{exchange, manager::blocking, PluginError, PluginManager, Result};

// 冒号不属于安装包标识字符。原生端不能被同名包、导入包或持久化的假记录冒充。
pub(super) const ID: &str = "native:marcel";
pub(super) const NAME: &str = "Marcel";
pub(super) const REVISION: &str = "1.0.0";
pub(super) const VERSION: &str = "1.0.0";
pub(super) const RANGE: &str = "^1";

pub(super) struct Contract {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub check_input: fn(&Value) -> Result<()>,
    pub check_result: fn(&Value) -> Result<()>,
    original: fn(&Value) -> Value,
    // 结果引用本次候选或会触及不可放宽的确认条件时，仍由调用方核验。
    accept: fn(&Value, Value) -> Result<Value>,
}

pub(super) const CONTRACTS: &[Contract] = &[
    Contract {
        id: "marcel.editor.save",
        name: "编辑器保存",
        description: "保存远程文件时自动调用。仅发送打开时和保存前的修改时间，不发送文件名、路径或正文。插件可取消保存或要求确认，不能跳过已有的覆盖确认。",
        check_input: |v| {
            if fields(v, 2)
                && v["loadedMtime"].is_u64()
                && v.get("remoteMtime").is_some_and(|t| t.is_null() || t.is_u64())
            {
                Ok(())
            } else {
                Err(invalid_input())
            }
        },
        check_result: |v| {
            if fields(v, 1) && matches!(v["action"].as_str(), Some("save" | "cancel" | "conflict")) {
                Ok(())
            } else {
                Err(invalid_result())
            }
        },
        original: save_action,
        accept: |input, result| {
            if result["action"] == "save" {
                Ok(save_action(input))
            } else {
                Ok(result)
            }
        },
    },
    Contract {
        id: "marcel.conversation.model",
        name: "新对话选模",
        description: "新建对话时自动调用。仅发送已允许的候选顺序和各项是否支持图片，不发送模型名、渠道、凭据或对话内容。插件可改变本次使用的模型及费用，不修改全局偏好。",
        check_input: |v| {
            if fields(v, 1) && v["candidates"].as_array().is_some_and(|options| {
                !options.is_empty() && options.iter().all(|c| fields(c, 1) && c["vision"].is_boolean())
            }) {
                Ok(())
            } else {
                Err(invalid_input())
            }
        },
        check_result: |v| {
            if fields(v, 1) && v["candidate"].is_u64() {
                Ok(())
            } else {
                Err(invalid_result())
            }
        },
        original: |_| json!({"candidate": 0}),
        accept: |input, result| {
            let count = input["candidates"].as_array().ok_or_else(invalid_input)?.len();
            if result["candidate"].as_u64().is_some_and(|i| i < count as u64) {
                Ok(result)
            } else {
                Err(invalid_result())
            }
        },
    },
    Contract {
        id: "marcel.files.order",
        name: "文件列表排序",
        description: "显示远程文件列表或在应用内浏览手机授权目录、本机 Linux 文件时自动调用。仅发送是否显示隐藏文件和筛选后的条目数，不发送路径、文件名、逐项属性或内容。插件可指定按目录、名称、大小或修改时间排序，不能增删条目。",
        check_input: |v| {
            if fields(v, 2)
                && v["showHidden"].is_boolean()
                && v["count"].as_u64().is_some_and(|n| n <= 9_007_199_254_740_991)
            {
                Ok(())
            } else {
                Err(invalid_input())
            }
        },
        check_result: check_file_order,
        original: |_| json!({"keys":[
            {"field":"directory","descending":true},
            {"field":"name","descending":false}
        ]}),
        accept: |_, result| Ok(result),
    },
];

fn check_file_order(v: &Value) -> Result<()> {
    const ALLOWED: &[&str] = &["directory", "name", "size", "modified"];
    let keys = v["keys"].as_array().ok_or_else(invalid_result)?;
    if !fields(v, 1) || keys.is_empty() || keys.len() > ALLOWED.len() {
        return Err(invalid_result());
    }
    for (i, key) in keys.iter().enumerate() {
        let field = key["field"].as_str().ok_or_else(invalid_result)?;
        if !fields(key, 2)
            || !key["descending"].is_boolean()
            || !ALLOWED.contains(&field)
            || keys[..i].iter().any(|k| k["field"] == field)
        {
            return Err(invalid_result());
        }
    }
    Ok(())
}

fn fields(v: &Value, count: usize) -> bool {
    v.as_object().is_some_and(|o| o.len() == count)
}

fn save_action(input: &Value) -> Value {
    if !input["remoteMtime"].is_null() && input["remoteMtime"] != input["loadedMtime"] {
        json!({"action":"conflict"})
    } else {
        json!({"action":"save"})
    }
}

fn invalid_input() -> PluginError {
    PluginError::Invalid("传入内置服务的参数不符合契约".into())
}

fn invalid_result() -> PluginError {
    PluginError::Invalid("插件返回的结果不符合内置服务契约，请检查本机插件协作设置".into())
}

pub(super) fn contract(id: &str) -> Option<&'static Contract> {
    CONTRACTS.iter().find(|c| c.id == id)
}

pub(super) fn provides(id: &str, requirement: &str) -> bool {
    contract(id).is_some()
        && semver::VersionReq::parse(requirement)
            .is_ok_and(|range| semver::Version::parse(VERSION).is_ok_and(|v| range.matches(&v)))
}

/// 已授权的反向调用只进入原实现，不能沿宿主的用户选择回到覆盖插件。
pub(super) fn invoke(id: &str, arguments: &Value) -> Result<Value> {
    let module = contract(id).ok_or_else(invalid_input)?;
    (module.check_input)(arguments)?;
    Ok((module.original)(arguments))
}

impl PluginManager {
    pub(crate) async fn call_native_module(
        &self,
        id: String,
        arguments: Value,
        request_id: String,
    ) -> Result<Value> {
        let module = contract(&id).ok_or_else(invalid_input)?;
        (module.check_input)(&arguments)?;
        let mut request = self.execution.start(request_id, None)?;
        let db = self.registry.clone();
        let plan = request
            .wait(blocking(move || {
                db.with_db(|db| {
                    let tx = db.transaction()?;
                    let plan = exchange::module_plan(&tx, &id)?;
                    tx.commit()?;
                    Ok(plan)
                })
            }))
            .await?;
        let Some((route, snapshot)) = plan else {
            request.before_commit()?;
            return Ok((module.original)(&arguments));
        };
        let mut host = self.clone();
        host.exchange = Some(Arc::new(OnceCell::new_with(Some(snapshot))));
        // 同一张票据从 IPC 传给客体。撤销不必等外层 Future 再次被调度才能到达工作线程。
        let result = host
            .invoke_module(&route, arguments.clone(), request)
            .await?;
        (module.check_result)(&result)?;
        (module.accept)(&arguments, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_order_accepts_only_display_metadata_and_distinct_sort_keys() {
        let id = "marcel.files.order";
        assert!(provides(id, "=1.0.0"));
        for count in [0, 9_007_199_254_740_991_u64] {
            assert!(invoke(id, &json!({"showHidden":true,"count":count})).is_ok());
        }
        for input in [
            json!({"showHidden":false}),
            json!({"count":1}),
            json!({"showHidden":0,"count":1}),
            json!({"showHidden":true,"count":-1}),
            json!({"showHidden":true,"count":0.5}),
            json!({"showHidden":true,"count":9_007_199_254_740_992_u64}),
            json!({"showHidden":true,"count":1,"path":"private"}),
            json!({"showHidden":true,"entries":[{"name":"private"}]}),
        ] {
            assert!(invoke(id, &input).is_err(), "{input}");
        }
        let check = contract(id).unwrap().check_result;
        let key = json!({"field":"name","descending":true});
        assert!(check(&json!({"keys":[key]})).is_ok());
        for result in [
            json!({"keys":key}),
            json!({"keys":[]}),
            json!({"keys":[key],"other":false}),
            json!({"keys":[{"field":"name"}]}),
            json!({"keys":[{"field":"name","descending":1}]}),
            json!({"keys":[{"field":"name","descending":true,"other":0}]}),
            json!({"keys":[{"field":"path","descending":true}]}),
            json!({"keys":[key,{"field":"name","descending":false}]}),
            json!({"keys":[key,key,key,key,key]}),
        ] {
            assert!(check(&result).is_err(), "{result}");
        }
    }

    #[test]
    fn only_contract_fields_cross_the_boundary_even_without_a_provider_schema() {
        assert!(provides("marcel.editor.save", "^1"));
        assert!(!provides("marcel.editor.save", "^2"));
        assert!(!provides("marcel.unknown", "^1"));
        for (id, arguments) in [
            ("unknown", json!({})),
            ("marcel.editor.save", json!({"loadedMtime":1})),
            (
                "marcel.editor.save",
                json!({"remoteMtime":null,"loadedMtime":1,"path":"private"}),
            ),
            ("marcel.conversation.model", json!({"candidates":[]})),
            (
                "marcel.conversation.model",
                json!({"candidates":[{"vision":true,"name":"private"}]}),
            ),
        ] {
            assert!(invoke(id, &arguments).is_err());
        }
        let save = contract("marcel.editor.save").unwrap();
        assert!((save.check_result)(&json!({"action":"save","other":true})).is_err());
        let input = json!({"loadedMtime":10,"remoteMtime":11});
        assert_eq!(
            (save.accept)(&input, json!({"action":"save"})).unwrap(),
            json!({"action":"conflict"})
        );
    }
}
