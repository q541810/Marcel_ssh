use super::*;
use std::io::Cursor;

fn request(input: Value, grants: &[&str]) -> Value {
    json!({"input": input, "grants": grants, "settings": {}, "accountId": null})
}

fn call(stage: &mut Stage, op: u32, message: Value) -> Value {
    let mut buffer = serde_json::to_vec(&message).unwrap();
    let len = buffer.len();
    buffer.resize(CAP, 0);
    let output = exchange(stage, op, len, &mut buffer).unwrap();
    serde_json::from_slice(&buffer[..output as usize]).unwrap()
}

fn ack(stage: &mut Stage, op: u32) -> Value {
    call(stage, op, json!({"progress": true}))
}

fn decode_file(output: &Value, name: &str, mime: &str) -> Vec<u8> {
    let file = &output["file"];
    assert_eq!(file["op"], "create");
    assert_eq!(file["name"], name);
    assert_eq!(file["mime"], mime);
    STANDARD.decode(file["base64"].as_str().unwrap()).unwrap()
}

#[test]
fn manifest_matches_operations_and_buffer() {
    let manifest: Value = serde_json::from_str(include_str!("manifest.in.json")).unwrap();
    assert_eq!(manifest["bufferBytes"], CAP);
    let services = &manifest["services"];
    assert_eq!(services["tools"][0]["op"], TEXT_STATS);
    assert_eq!(services["tools"][1]["op"], FILE_REPORT);
    assert_eq!(services["providers"][0]["op"], IMAGE);
    assert!(services.get("routes").is_none());
}

#[test]
fn text_only_grant_handles_mixed_writing_without_repeating_it() {
    let input = json!({"arguments": {"text": "  Marcel P4\r\n手机端  "}});
    let response = call(
        &mut Stage::Start,
        TEXT_STATS,
        request(input, &["tool:text-stats"]),
    );
    let summary = response["result"]["text"].as_str().unwrap();
    assert!(summary.contains("11 个非空白字符，含 3 个汉字、2 个其他词"));
    assert!(summary.contains("2 秒"));
    assert!(!summary.contains("Marcel"));
    assert_eq!(
        stats(" \t\n")["result"]["text"],
        "共 0 个非空白字符，含 0 个汉字、0 个其他词（连续字母或数字）。阅读约需 0 秒。"
    );
    assert!(stats(&"字".repeat(301))["result"]["text"]
        .as_str()
        .unwrap()
        .contains("1 分 1 秒"));
}

#[test]
fn check_file_grants_before_requesting_even_one_step() {
    let report = json!({"arguments": {}});
    for grants in [
        vec!["tool:file-report"],
        vec!["tool:file-report", "files.read"],
        vec!["tool:file-report", "files.write"],
    ] {
        let denied = call(
            &mut Stage::Start,
            FILE_REPORT,
            request(report.clone(), &grants),
        );
        let hint = denied["result"]["text"].as_str().unwrap();
        assert!(hint.contains("权限"));
        for key in ["files.read", "files.write"] {
            assert_eq!(hint.contains(key), !grants.contains(&key));
        }
        assert!(denied.get("file").is_none());
        assert!(denied.get("progress").is_none());
    }
    let input = request(json!({"prompt": "星夜"}), &["provider:imageGeneration"]);
    let denied = call(&mut Stage::Start, IMAGE, input);
    assert!(denied["result"]["text"]
        .as_str()
        .unwrap()
        .contains("files.write"));
    assert!(denied.get("file").is_none());
}

#[test]
fn selected_file_yields_a_new_report_without_content_or_input_handle() {
    let mut stage = Stage::Start;
    let grants = ["tool:file-report", "files.read", "files.write"];
    let initial = request(json!({"arguments": {}}), &grants);
    assert_eq!(
        call(&mut stage, FILE_REPORT, initial)["progress"]["percent"],
        10
    );
    assert_eq!(ack(&mut stage, FILE_REPORT), json!({"file":{"op":"pick"}}));
    let selected =
        json!({"file":{"name":"周末 🌊.txt", "mime":"text/plain", "size":1536, "id":"original"}});
    assert_eq!(
        call(&mut stage, FILE_REPORT, selected)["progress"]["percent"],
        75
    );
    let bytes = decode_file(&ack(&mut stage, FILE_REPORT), "report.txt", "text/plain");
    let report = String::from_utf8(bytes).unwrap();
    assert!(report.contains("周末 🌊.txt"));
    assert!(report.contains("1536"));
    assert!(report.contains("1.50 KiB"));
    assert!(!report.contains("original"));
    let result = call(&mut stage, FILE_REPORT, json!({"file":{"id":"new-report"}}));
    assert_eq!(result["result"]["files"], json!(["new-report"]));
    assert_eq!(
        result["result"]["text"],
        "文件「周末 🌊.txt」共 1536 字节，已生成大小报告。"
    );
}

fn landscape(prompt: &str, size: Option<&str>) -> Vec<u8> {
    let mut stage = Stage::Start;
    let input = request(
        json!({"prompt":prompt,"size":size}),
        &["provider:imageGeneration", "files.write"],
    );
    assert_eq!(call(&mut stage, IMAGE, input)["progress"]["percent"], 10);
    assert_eq!(ack(&mut stage, IMAGE)["progress"]["percent"], 75);
    let bytes = decode_file(&ack(&mut stage, IMAGE), "landscape.png", "image/png");
    let result = call(&mut stage, IMAGE, json!({"file":{"id":"new-png"}}));
    assert_eq!(result["result"]["files"], json!(["new-png"]));
    assert!(result["result"]["text"]
        .as_str()
        .unwrap()
        .contains("未使用 AI"));
    bytes
}

#[test]
fn prompt_drives_decodable_landscape_and_size_only_selects_orientation() {
    for (size, expected) in [
        (None, (384, 240)),
        (Some("1024×1024"), (320, 320)),
        (Some("768x1024"), (240, 384)),
        (Some("999999999999x1"), (384, 240)),
    ] {
        let bytes = landscape("星夜", size);
        let mut decoder = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
        let frame = decoder.next_frame(&mut pixels).unwrap();
        assert_eq!((frame.width, frame.height), expected);
        assert!(pixels.contains(&255));
        assert!(pixels.contains(&240));
    }
    assert_eq!(landscape("夕阳", None), landscape("夕阳", None));
    assert_ne!(landscape("夕阳", None), landscape("夕阳 湖畔", None));
}

#[test]
fn invalid_or_out_of_order_messages_do_not_create_or_return_files() {
    assert!(exchange(&mut Stage::Start, TEXT_STATS, 2, &mut [0]).is_none());
    assert!(exchange(&mut Stage::Start, IMAGE, 1, &mut [0xff]).is_none());
    assert!(Stage::Start
        .step(FILE_REPORT, &json!({"file": {"id":"replay"}}))
        .is_none());
    let mut stage = Stage::Pick;
    assert!(stage.step(IMAGE, &json!({"progress":true})).is_none());
    assert!(stage.step(FILE_REPORT, &json!({"progress":true})).is_none());
    assert!(Stage::Selected
        .step(FILE_REPORT, &json!({"file":{"name":"../a","size":0}}))
        .is_none());
    let grants = ["tool:file-report", "files.read", "files.write"];
    let attempt = request(json!({"arguments":{"path":"C:\\a"}}), &grants);
    assert!(call(&mut Stage::Start, FILE_REPORT, attempt)
        .get("file")
        .is_none());
}
