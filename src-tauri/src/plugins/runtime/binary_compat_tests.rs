use super::{tests::manifest as base_manifest, validate, Guest, Manifest, RUNTIME_JS};
use serde_json::{json, Value};

fn manifest() -> Manifest {
    let mut manifest = base_manifest();
    manifest.api = "^2.9".into();
    manifest.runtime = RUNTIME_JS.into();
    manifest.runtime_features = vec!["js.compat".into()];
    manifest.buffer_bytes = 4096;
    manifest
}

fn run(source: &str) -> Value {
    let manifest = manifest();
    validate(source.as_bytes(), &manifest).unwrap();
    let mut guest = Guest::load(source.as_bytes(), &manifest, &[], || false).unwrap();
    let text = guest.call(1, "", || false).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn binary_helpers_are_opt_in_and_also_work_for_offline_conversion() {
    let code = br#"export function run(){return [
        typeof Buffer, typeof URL, typeof URLSearchParams, typeof TextEncoder, typeof TextDecoder
    ]}"#;
    let mut m = manifest();
    let mut guest = Guest::load_offline(code, &m, || false).unwrap();
    assert_eq!(
        guest.call(1, "", || false).unwrap(),
        serde_json::to_string(&["function"; 5]).unwrap()
    );
    m.runtime_features.clear();
    let mut legacy = Guest::load(code, &m, &[], || false).unwrap();
    assert_eq!(
        legacy.call(1, "", || false).unwrap(),
        serde_json::to_string(&["undefined"; 5]).unwrap()
    );
}

#[test]
fn utf8_streams_have_private_carry_bom_and_correct_boundaries() {
    let actual = run(r#"
        import {TextDecoder, TextEncoder} from "node:util";
        export function run() {
            const encoder = new TextEncoder();
            const d = new TextDecoder("utf8", {fatal:true});
            const other = new TextDecoder();
            let text = "", next = "";
            const stream = {stream:true};
            for (const v of encoder.encode("\ufeff中文🙂�\ufeff")) {
                text += d.decode(Uint8Array.of(v), stream);
                next += other.decode(Uint8Array.of(97), stream);
            }
            const out = new Uint8Array(6).fill(255);
            const wrote = encoder.encodeInto("中🙂", out);
            return [text + d.decode(), next.length, [...out], wrote, d.decode(encoder.encode("\ud900")),
                    new TextDecoder("utf-8",{ignoreBOM:true}).decode(encoder.encode("\ufeffa"))];
        }"#);
    assert_eq!(
        actual,
        json!(["中文🙂�\u{feff}", 19, [228,184,173,255,255,255], {"read":1,"written":3}, "�", "\u{feff}a"])
    );
}

#[test]
fn strict_decoder_distinguishes_replacement_characters_from_malformed_input() {
    let actual = run(r#"
        export function run() {
            const d = new TextDecoder("utf-8", {fatal:true});
            const stream = {stream:true};
            const rejected = fn => { try { fn(); return false; } catch(e) { return e instanceof TypeError; } };
            d.decode(Uint8Array.of(228), stream);
            const broken = rejected(() => d.decode(Uint8Array.of(97)));
            d.decode(Uint8Array.of(240,159), stream);
            const incomplete = rejected(() => d.decode());
            const invalid = rejected(() => d.decode(Uint8Array.of(255)));
            const lossy = new TextDecoder();
            const a = lossy.decode(Uint8Array.of(255,228), stream);
            const b = lossy.decode(Uint8Array.of(184,173,228), stream);
            return [broken, incomplete, invalid, d.decode(Buffer.from("�好")), a + b + lossy.decode()];
        }"#);
    assert_eq!(actual, json!([true, true, true, "�好", "�中�"]));
}

#[test]
fn decoding_spans_native_blocks_and_respects_heap_and_url_limits() {
    let actual = run(r#"
        export function run() {
            const n = 1024 * 1024;
            const bytes = new Uint8Array(n + 10).fill(97);
            bytes.set(Buffer.from("中🙂"), n - 1);
            const text = new TextDecoder("utf8", {fatal:true}).decode(bytes);
            let tooLong = false;
            try { new URL("https://t.invalid/" + "a".repeat(n)); }
            catch (error) { tooLong = error instanceof RangeError; }
            return [text.length, text.slice(n-1,n+2), tooLong];
        }"#);
    assert_eq!(actual, json!([1024 * 1024 + 6, "中🙂", true]));
    // 64 MiB 超过 QuickJS 实例上限。使用兼容接口不能改成在宿主无限分配。
    let mut guest = Guest::load(
        b"export function run(){return Buffer.alloc(64*1024*1024).length}",
        &manifest(),
        &[],
        || false,
    )
    .unwrap();
    assert!(guest.call(1, "", || false).is_err());
}

#[test]
fn buffer_preserves_byte_offsets_and_supports_common_encodings() {
    let actual = run(r#"
        import { Buffer, atob, btoa } from "node:buffer";
        export function run() {
            const data = Uint8Array.of(48,251,255,49);
            const shared = Buffer.from(data.buffer, 1, 2);
            const copy = Buffer.from(shared);
            shared.slice(0, 1)[0] = 0;
            const part = Buffer.from("你好🙂");
            const combined = Buffer.concat([part.subarray(0, 2), part.slice(2)]);
            const dest = Buffer.alloc(5, "x");
            const written = dest.write("你好");
            return [copy.toString("hex"), data[1], copy.toString("base64"), copy.toString("base64url"),
                    Buffer.from("-_8","base64url").equals(copy), Buffer.isBuffer(combined), combined.toString(),
                    Buffer.byteLength("你好🙂"), Buffer.from("abc", "utf16le").toString("utf16le"),
                    written, dest.toString(), btoa(atob("AP8=")), Buffer.from([255]).toString("latin1")];
        }"#);
    assert_eq!(
        actual,
        json!([
            "fbff",
            0,
            "+/8=",
            "-_8",
            true,
            true,
            "你好🙂",
            10,
            "abc",
            3,
            "你xx",
            "AP8=",
            "ÿ"
        ])
    );
}

#[test]
fn urls_use_the_host_parser_and_search_params_stay_live_in_both_directions() {
    let actual = run(r#"
        import { URL, URLSearchParams } from "node:url";
        export function run() {
            const u = new URL("../路径?q=a+b&q=c#top", "https://TEST.invalid:443/root/v1/");
            const params = u.searchParams;
            const before = [u.origin, u.pathname, params.getAll("q")];
            params.set("q", "中+");
            params.append("a", "a b");
            params.sort();
            const sorted = u.href;
            u.search = "?p=%FF&k=1&k=2";
            const fresh = [...params];
            u.href = "https://else.invalid:8080/page";
            u.port = "8443";
            params.append("p", "~");
            const other = new URLSearchParams([["a",1],["a",2],["b","ok"]]);
            other.delete("a", "1");
            return [before, sorted, fresh, u.href, u.searchParams === params,
                    URL.canParse("broken"), URL.parse("bad"), [...other.keys()], other.size,
                    new URL("blob:".repeat(1024)+"https://test.invalid/id").origin];
        }"#);
    assert_eq!(
        actual,
        json!([
            [
                "https://test.invalid",
                "/root/%E8%B7%AF%E5%BE%84",
                ["a b", "c"]
            ],
            "https://test.invalid/root/%E8%B7%AF%E5%BE%84?a=a+b&q=%E4%B8%AD%2B#top",
            [["p", "�"], ["k", "1"], ["k", "2"]],
            "https://else.invalid:8443/page?p=%7E",
            true,
            false,
            null,
            ["a", "b"],
            2,
            "null"
        ])
    );
}
