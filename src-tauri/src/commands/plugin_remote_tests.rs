use super::*;
use crate::agent::risk::{RiskRuleOverride, RuleConfig};
use serde_json::json;

fn request(operation: &str, path: &str, input: &str) -> FileRequest {
    FileRequest {
        id: "plugin".into(),
        revision: "r1".into(),
        entry: "menu".into(),
        operation: operation.into(),
        request_id: "r".into(),
        permit: None,
        session_id: "selected".into(),
        path: path.into(),
        is_directory: true,
        size: None,
        input: input.into(),
    }
}

#[test]
fn only_one_name_can_be_used_below_or_beside_the_selection() {
    for (op, path, expected) in [
        ("files.mkdir", "/", "/新文件夹"),
        ("files.mkdir", "/a/b", "/a/b/新文件夹"),
        ("files.rename", "/a/b", "/a/新文件夹"),
        ("files.rename", "/a", "/新文件夹"),
    ] {
        let plan = request(op, path, "新文件夹").plan().unwrap();
        assert_eq!(plan.destination.as_deref(), Some(expected));
        for input in [
            "",
            " ",
            "..",
            ".",
            "a/b",
            "/etc",
            "a\\b",
            "..\\x",
            "x\u{202e}",
            "a\r",
            "\0",
        ] {
            assert!(request(op, path, input).plan().is_err(), "{op} {input:?}");
        }
    }
    // SFTP 不经 shell，正常的特殊字符无需转义或删改。
    assert_eq!(
        request("files.rename", "/a/b", " $x '(3)'")
            .plan()
            .unwrap()
            .destination
            .as_deref(),
        Some("/a/ $x '(3)'")
    );
    assert!(request("files.rename", "/", "x").plan().is_err());
    assert!(request("files.rename", "/a/b", "b").plan().is_err());
    assert!(request("files.delete", "/a", "").plan().is_err());
    assert!(request("files.list", "/a", "/b").plan().is_err());
    for path in [
        "",
        "tmp",
        "/a/../b",
        "/./a",
        "//a",
        "/a/",
        "/a/\u{2067}b",
        "/a\nb",
    ] {
        assert!(request("files.list", path, "").plan().is_err(), "{path:?}");
    }
    let mut file = request("files.list", "/a", "");
    file.is_directory = false;
    file.size = Some(1);
    assert!(file.plan().is_err());
    file.operation = "files.mkdir".into();
    file.input = "folder".into();
    assert!(file.plan().is_err());
}

#[test]
fn review_binds_the_connection_generation_target_and_reviewed_name() {
    let mut req = request("files.mkdir", "/repo", "target");
    let stamp = req.stamp(10, false).unwrap();
    assert_ne!(stamp, req.stamp(11, false).unwrap());
    assert_ne!(stamp, req.stamp(10, true).unwrap());
    req.input = "another".into();
    assert_ne!(stamp, req.stamp(10, false).unwrap());
    req.input = "target".into();
    req.path = "/other".into();
    assert_ne!(stamp, req.stamp(10, false).unwrap());
    req.path = "/repo".into();
    req.session_id = "elsewhere".into();
    assert_ne!(stamp, req.stamp(10, false).unwrap());
}

#[test]
fn protected_paths_apply_to_source_and_destination_but_not_read_only_listing() {
    let policy = SecurityPolicy::from_user_settings(&["/srv/prod".into()], 10);
    let deny = policy.clone().with_rules(RuleConfig::new(
        [(
            "protected_paths".into(),
            RiskRuleOverride {
                level: Some(Disposition::Deny),
                ..Default::default()
            },
        )]
        .into(),
        vec![],
    ));
    for req in [
        request("files.rename", "/srv/prod", "dev"),
        request("files.rename", "/srv/dev", "prod"),
        request("files.mkdir", "/srv", "prod"),
    ] {
        let plan = req.plan().unwrap();
        assert!(req.protected(&plan, &policy).unwrap());
        assert!(req.protected(&plan, &deny).is_err());
    }
    let req = request("files.list", "/srv/prod", "");
    assert!(!req.protected(&req.plan().unwrap(), &deny).unwrap());
}

fn attrs(mode: u32, size: u64) -> FileAttributes {
    FileAttributes {
        permissions: Some(mode),
        size: Some(size),
        ..Default::default()
    }
}

#[test]
fn only_a_confirmed_missing_destination_allows_a_write() {
    let status = |code| {
        Err(SftpError::Status(russh_sftp::protocol::Status {
            id: 1,
            status_code: code,
            error_message: String::new(),
            language_tag: String::new(),
        }))
    };
    assert!(destination_missing(status(StatusCode::NoSuchFile)).unwrap());
    for code in [
        StatusCode::Failure,
        StatusCode::PermissionDenied,
        StatusCode::ConnectionLost,
    ] {
        assert!(destination_missing(status(code)).is_err());
    }
    for mode in [0o100644, 0o040755, 0o120777] {
        assert!(!destination_missing(Ok(attrs(mode, 0))).unwrap());
    }
}

#[test]
fn source_type_and_size_must_still_match_and_symlink_is_not_followed() {
    let mut req = request("files.rename", "/repo/file", "next");
    let file = attrs(0o100644, 12);
    let folder = attrs(0o040755, 99);
    let link = attrs(0o120777, 12);
    req.check_source(&folder).unwrap();
    assert!(req.check_source(&file).is_err());
    assert!(req.check_source(&link).is_err());
    assert!(req.check_source(&attrs(0o060660, 12)).is_err());
    assert!(req.check_source(&attrs(0o140777, 12)).is_err());
    req.is_directory = false;
    req.size = Some(12);
    req.check_source(&file).unwrap();
    assert!(req.check_source(&link).is_err());
    assert!(req.check_source(&folder).is_err());
    assert!(req.check_source(&attrs(0o140777, 12)).is_err());
    assert!(req.check_source(&attrs(0o100644, 11)).is_err());
    req.size = Some(0);
    let mut unknown = attrs(0o100644, 0);
    unknown.size = None;
    assert!(req.check_source(&unknown).is_err());
}

#[test]
fn listing_joins_pages_without_exposing_parent_paths_or_permissions() {
    let mut list = Listing::new();
    list.add_page(vec![
        ("a\"文件".into(), attrs(0o100644, 4)),
        ("folder".into(), attrs(0o040755, 15)),
    ])
    .unwrap();
    list.add_page(vec![]).unwrap();
    list.add_page(vec![
        ("link".into(), attrs(0o120777, 5)),
        ("socket".into(), attrs(0o140777, 12)),
    ])
    .unwrap();
    let output = list.finish().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output).unwrap(),
        json!([
            {"name":"a\"文件","isDirectory":false,"isSymlink":false,"size":4},
            {"name":"folder","isDirectory":true,"isSymlink":false},
            {"name":"link","isDirectory":false,"isSymlink":true},
            {"name":"socket","isDirectory":false,"isSymlink":false},
        ])
    );
    assert_eq!(Listing::new().finish().unwrap(), "[]");
    assert!(Listing::new()
        .add_page(vec![("/secret/path".into(), attrs(0o100644, 2))])
        .is_err());
}

#[test]
fn listing_enforces_the_encoded_budget_while_reading_and_reserves_the_closing_bracket() {
    let file = |name: String| vec![(name, attrs(0o100644, 2))];
    let mut small = Listing::new();
    small.add_page(file("x".into())).unwrap();
    let overhead = small.finish().unwrap().len() - 1;
    let mut exact = Listing::new();
    exact
        .add_page(file("x".repeat(MAX_BUFFER_BYTES - overhead)))
        .unwrap();
    assert_eq!(exact.finish().unwrap().len(), MAX_BUFFER_BYTES);

    // 每个换行会转义为两个字节，按原始文件名计量会放过这份回包。
    let mut list = Listing::new();
    let mut pages = 0;
    while pages < 128 {
        pages += 1;
        if list.add_page(file("\n".repeat(16 * 1024))).is_err() {
            break;
        }
    }
    assert_eq!(pages, 32);
    assert!(list.output.len() < MAX_BUFFER_BYTES);
    let mut huge = Listing::new();
    assert!(huge
        .add_page(file("x".repeat(MAX_BUFFER_BYTES * 2)))
        .is_err());
    assert!(huge.output.len() < MAX_BUFFER_BYTES);
}

#[test]
fn listing_stops_a_peer_sending_empty_pages_without_eof() {
    let mut list = Listing::new();
    for _ in 0..7 {
        list.add_page(Vec::new()).unwrap();
    }
    list.add_page(vec![("valid".into(), attrs(0o100644, 10))])
        .unwrap();
    for _ in 0..7 {
        list.add_page(Vec::new()).unwrap();
    }
    assert!(list.add_page(Vec::new()).is_err());
}
