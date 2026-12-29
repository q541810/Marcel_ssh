use super::*;

fn initial() -> Value {
    let manifest: Value = serde_json::from_str(include_str!("manifest.in.json")).unwrap();
    assert_eq!(manifest["bufferBytes"], CAP);
    assert_eq!(manifest["services"]["providers"][0]["op"], GENERATE);
    let mut settings = json!({});
    for field in manifest["services"]["settings"].as_array().unwrap() {
        settings[field["id"].as_str().unwrap()] = field["default"].clone();
    }
    json!({
        "input":{"prompt":"雨后的街头"},
        "settings":settings,
        "accountId":"local-account",
        "grants":manifest["permissions"]["required"]
    })
}

fn invoke(stage: &mut Stage, message: Value) -> Option<Value> {
    let mut io = serde_json::to_vec(&message).unwrap();
    let size = io.len();
    io.resize(CAP, 0);
    let n = exchange(stage, GENERATE, size, &mut io)?;
    Some(serde_json::from_slice(&io[..n as usize]).unwrap())
}

#[test]
fn sends_one_transfer_then_returns_only_the_host_file() {
    let mut stage = Stage::Start;
    let request = invoke(&mut stage, initial()).unwrap();
    assert_eq!(
        request,
        json!({"transfer":{
            "route":"generate",
            "body":{"prompt":"雨后的街头","model":"image-model"},
            "output":{"name":"generated.png","mime":"image/png","base64Path":"/data/0/b64_json"}
        }})
    );
    let file =
        json!({"file":{"id":"new-file","name":"generated.png","mime":"image/png","size":89}});
    assert_eq!(
        invoke(&mut stage, file).unwrap(),
        json!({"result":{"text":"图片已生成。","files":["new-file"]}})
    );
    assert!(invoke(&mut stage, initial()).is_none());
}

#[test]
fn serializes_strings_and_only_forwards_expected_fields() {
    let prompt = "雪山\n\",\"model\":\"bad\",\"n\":100,\"x\":\"";
    let model = "测试\"模型\\β";
    let mut message = initial();
    message["settings"] = json!({"model":model, "explicit-base64":true});
    message["input"] = json!({
        "prompt":prompt, "size":"1024x1024", "model":"other",
        "route":"other", "response_format":"url", "n":100
    });
    let output = invoke(&mut Stage::Start, message).unwrap();
    assert_eq!(output["transfer"]["route"], "generate");
    assert_eq!(
        output["transfer"]["body"],
        json!({"model":model, "prompt":prompt, "size":"1024x1024", "response_format":"b64_json"})
    );
}

#[test]
fn invalid_parameters_or_missing_grants_never_request_a_transfer() {
    let base = initial();
    let denied = |message| {
        let mut stage = Stage::Start;
        let result = invoke(&mut stage, message).unwrap();
        assert!(result.get("transfer").is_none());
        assert!(nonempty(&result["result"]["text"]).is_some());
        assert!(invoke(&mut stage, initial()).is_none());
    };
    for index in 0..base["grants"].as_array().unwrap().len() {
        let mut message = base.clone();
        message["grants"].as_array_mut().unwrap().remove(index);
        denied(message);
    }
    for (field, value) in [
        ("/accountId", Value::Null),
        ("/settings/model", json!("  ")),
        ("/input/prompt", json!("\n")),
        ("/input/prompt", json!({"n":12})),
    ] {
        let mut message = base.clone();
        *message.pointer_mut(field).unwrap() = value;
        denied(message);
    }
    for size in [json!(" "), json!(false)] {
        let mut message = base.clone();
        message["input"]["size"] = size;
        denied(message);
    }
}

#[test]
fn rejects_unexpected_replies_without_retrying_or_echoing_them() {
    for reply in [
        initial(),
        json!({"response":{"status":200,"body":{"data":[{"b64_json":"private"}]}}}),
        json!({"file":{"id":"", "mime":"image/png", "size":88}}),
        json!({"file":{"id":"a", "mime":"image/jpeg", "size":88}}),
        json!({"file":{"id":"a", "mime":"image/png", "size":0}}),
    ] {
        let mut stage = Stage::Start;
        invoke(&mut stage, initial()).unwrap();
        assert!(invoke(&mut stage, reply).is_none());
        assert!(invoke(&mut stage, initial()).is_none());
    }
}

#[test]
fn rejects_malformed_abi_calls_and_short_output_buffers() {
    let mut buffer = serde_json::to_vec(&initial()).unwrap();
    let len = buffer.len();
    assert!(exchange(&mut Stage::Start, 2, len, &mut buffer).is_none());
    assert!(exchange(&mut Stage::Start, GENERATE, len + 1, &mut buffer).is_none());
    assert!(exchange(&mut Stage::Start, GENERATE, len - 1, &mut buffer).is_none());
    assert!(exchange(&mut Stage::Start, GENERATE, 2, &mut [b'{', b'}']).is_none());
}
