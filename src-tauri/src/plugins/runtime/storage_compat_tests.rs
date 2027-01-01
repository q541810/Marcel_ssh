use super::{tests::manifest as base_manifest, validate, Guest, Manifest, RUNTIME_JS};
use crate::plugins::{
    package::{digest, Services, ACCOUNT_USE, HOST_INFO, STORAGE_LOCAL},
    simulation::OfflineHost,
    tests::{archive_with, install_with_grants},
    Installed, PluginManager, ServiceChange,
};
use serde_json::{json, Value};
use uuid::Uuid;
use zeroize::Zeroizing;

fn manifest() -> Manifest {
    let mut m = base_manifest();
    m.api = "^2.9".into();
    m.runtime = RUNTIME_JS.into();
    m.runtime_features = vec!["js.compat".into()];
    m.buffer_bytes = 8192;
    m.permissions.optional = vec![STORAGE_LOCAL.into(), HOST_INFO.into()];
    m.services = Some(Services::default());
    m
}

fn bundle(source: &str, accounts: bool) -> Vec<u8> {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["moduleSha256"] = json!(digest(source.as_bytes()));
    if accounts {
        m["permissions"]["required"] = json!([ACCOUNT_USE, "network:models"]);
        m["services"]["accounts"] = json!({});
        m["services"]["routes"] = json!([{
            "id":"models","name":"测试","method":"GET","useAccount":true,
            "endpoint":"https://offline.example.invalid/never-send"
        }]);
    }
    archive_with(m, source.as_bytes().to_vec())
}

#[tokio::test]
async fn virtual_files_share_the_real_plugin_storage_workflow_and_support_bytes() {
    let bytes = bundle(
        r#"
        import { promises } from "node:fs";
        import fs, {readFile} from "node:fs/promises";
        import path from "node:path";
        export async function run(op, wire, host) {
          const file = path.join("cache", "temp", "..", "结果.txt");
          const what = JSON.parse(wire).input;
          if (what === "save") {
            await promises.writeFile(file, "一二三😊", { encoding:"utf8" });
            await host.fs.writeFile("cache/bin", new Uint8Array([1,0,255,3]).subarray(1,3));
            return {result: path.dirname(file) + "/" + path.basename(file, ".txt") + path.extname(file)};
          }
          if (what === "read") {
            await fs.access("./cache/结果.txt", fs.constants.R_OK);
            return {result:(await host.fs.readFile(file, "utf-8")) + (await readFile("cache/bin")).toString("hex")};
          }
          if (what === "remove") {
            await fs.unlink(file);
            await host.fs.rm(file, {force:true});
            return {result: String(await fs.exists(file))};
          }
          try { await readFile(file); } catch (e) { return {result:e.code}; }
          return {result:"unexpected"};
        }
        "#,
        false,
    );
    let host = OfflineHost::install(&bytes, &[STORAGE_LOCAL], |_| panic!("no HTTP"))
        .await
        .unwrap();
    for (step, expected) in [
        ("save", "cache/结果.txt"),
        ("read", "一二三😊00ff"),
        ("remove", "false"),
        ("missing", "ENOENT"),
    ] {
        let result = host.run("echo", step, step).await.unwrap();
        assert_eq!(result.output, expected);
    }
}

#[tokio::test]
async fn files_are_scoped_to_the_selected_account_and_old_revisions_cannot_read_them() {
    // 仅临时目录和 cfg(test) 的内存 vault。插件没有任何 HTTP 步骤。
    let bytes = bundle(
        r#"
        import fs from "node:fs/promises";
        export async function run(op, wire) {
          const value = JSON.parse(wire).input;
          if (value) await fs.writeFile("memo", value);
          return {result: await fs.exists("memo") ? await fs.readFile("memo", "utf8") : "none"};
        }
        "#,
        true,
    );
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let current = install_with_grants(
        &manager,
        &bytes,
        vec![
            ACCOUNT_USE.into(),
            "network:models".into(),
            STORAGE_LOCAL.into(),
        ],
    )
    .await
    .unwrap();
    let request = || Uuid::new_v4().to_string();
    let switch = |p: &Installed, change| {
        manager.configure(p.manifest.id.clone(), p.revision.clone(), change, request())
    };
    let account = |label: &str| ServiceChange::AddKey {
        label: label.to_owned(),
        key: Zeroizing::new("synthetic-offline-value".to_owned()),
    };
    let run = |p: &Installed, input: &str| {
        manager.run(
            p.manifest.id.clone(),
            p.revision.clone(),
            "echo".into(),
            input.into(),
            request(),
        )
    };
    let first = switch(&current, account("甲")).await.unwrap();
    let account_id = first
        .services
        .as_ref()
        .unwrap()
        .active_account
        .clone()
        .unwrap();
    assert_eq!(run(&first, "a").await.unwrap().output, "a");
    let second = switch(&first, account("乙")).await.unwrap();
    assert!(run(&first, "").await.is_err());
    assert_eq!(run(&second, "").await.unwrap().output, "none");
    assert_eq!(run(&second, "b").await.unwrap().output, "b");
    let back = switch(&second, ServiceChange::SelectAccount { account_id })
        .await
        .unwrap();
    assert_eq!(run(&back, "").await.unwrap().output, "a");
}

#[test]
fn ungranted_storage_info_and_offline_conversion_fail_closed() {
    let source = br#"
        import os from "node:os";
        import fs from "node:fs/promises";
        export async function run(op, wire, host) {
          let platform;
          try { platform = os.platform(); } catch (e) { platform = e.code; }
          try { await fs.readFile("test"); } catch(e) {
            return [e.code, platform, host.fs === null, host.os === null];
          }
          return "unexpected";
        }
    "#;
    let m = manifest();
    let mut denied = Guest::load(source, &m, &[], || false).unwrap();
    let mut offline = Guest::load_offline(source, &m, || false).unwrap();
    for guest in [&mut denied, &mut offline] {
        let out = guest.invoke(1, "{}", true, || false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            json!(["EACCES", "EACCES", true, true])
        );
    }
    let mut granted = Guest::load(
        source,
        &m,
        &[STORAGE_LOCAL.into(), HOST_INFO.into()],
        || false,
    )
    .unwrap();
    let out = granted.call(1, "{}", || false).unwrap(); // 事件调用无步骤
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!(["EACCES", platform, true, false])
    );
    let step = granted.invoke(1, "{}", true, || false).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&step).unwrap(),
        json!({"storage":{"op":"get","key":"js.fs:test"}})
    );
}

#[test]
fn saved_file_handles_do_not_enable_storage_in_a_subsequent_stream_event() {
    let source = br#"
        import fs from "node:fs/promises";
        let previous;
        export async function run(op, wire, host) {
          if (op === 1) { previous = host.fs; return {result:"ok"}; }
          const denied = [];
          for (const api of [previous, fs]) {
            try { await api.readFile("memo"); } catch { denied.push(true); }
          }
          return denied;
        }
    "#;
    let mut guest = Guest::load(source, &manifest(), &[STORAGE_LOCAL.into()], || false).unwrap();
    assert_eq!(
        guest.invoke(1, "{}", true, || false).unwrap(),
        r#"{"result":"ok"}"#
    );
    assert_eq!(guest.call(2, "{}", || false).unwrap(), "[true,true]");
}

#[test]
fn paths_are_checked_before_requesting_any_storage_step() {
    let source = br#"
        import {writeFile} from "node:fs/promises";
        export async function run(op, name) {
          try { await writeFile(name, "never"); } catch (e) { return e.code; }
          return "unexpected";
        }
    "#;
    let mut guest = Guest::load(source, &manifest(), &[STORAGE_LOCAL.into()], || false).unwrap();
    for invalid in [
        "",
        ".",
        "../x",
        "foo/../../x",
        "/path",
        "C:/x",
        "C:\\x",
        "\\\\server",
        "dir/",
        "a\0x",
        "file://x",
    ] {
        assert_eq!(guest.invoke(1, invalid, true, || false).unwrap(), "EINVAL");
    }
}

#[test]
fn gzip_and_both_deflate_formats_roundtrip_in_the_guest_and_enforce_limits() {
    let source = r#"
        import { gzipSync, gunzipSync, deflateSync, inflateSync } from "node:zlib";
        export function run(op, input, host) {
          const { deflateRawSync, inflateRawSync } = host.zlib;
          const result = [];
          for (const [compress, decompress] of [
            [gzipSync, gunzipSync], [deflateSync, inflateSync], [deflateRawSync, inflateRawSync]
          ]) {
            const bytes = compress(input, {level:6});
            result.push(decompress(bytes).toString("utf8"));
            try { decompress(bytes, {maxOutputLength:2}); } catch (e) { result.push(e.name); }
            try { decompress(bytes.subarray(0, bytes.length - 2)); } catch (e) { result.push(e.name); }
          }
          return result;
        }
    "#;
    let mut guest = Guest::load(source.as_bytes(), &manifest(), &[], || false).unwrap();
    let text = "测试😊\0文字";
    let result = guest.call(1, text, || false).unwrap();
    let expected = [text, "RangeError", "TypeError"].repeat(3);
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!(expected)
    );
}

#[test]
fn normal_packages_and_unknown_native_modules_stay_unavailable() {
    let mut m = manifest();
    let code = |name: &str| format!(r#"import "{name}"; export function run() {{}}"#);
    assert!(validate(code("node:child_process").as_bytes(), &m).is_err());
    let sync = br#"import {readFileSync} from "node:fs"; export function run() { return readFileSync("x") }"#;
    assert!(Guest::load(sync, &m, &[], || false).is_err());
    m.runtime_features.clear();
    for module in [
        "node:fs",
        "node:fs/promises",
        "node:path",
        "node:os",
        "node:zlib",
    ] {
        assert!(validate(code(module).as_bytes(), &m).is_err());
    }
}
