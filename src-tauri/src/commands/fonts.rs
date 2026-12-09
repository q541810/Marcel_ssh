//! 本机已安装字体的枚举（界面字体选择器用，前端 `lib/systemFonts.ts`）。
//!
//! 为什么不用浏览器的 `navigator.queryLocalFonts()`：它要 LocalFonts 权限，Tauri 要到 2.12
//! 才暴露处理该权限的 API（本仓库锁的是 2.10.3），而且 macOS / Linux / Android 的平台后端
//! 都还不支持。这里用 fontdb 扫系统字体目录、读字体文件的 name table —— 纯 Rust、不碰系统
//! API，Android 交叉编译不受影响。
//!
//! Android 上装不了自定义字体（fontdb 也不扫 Android 的字体目录），恒返回空列表：界面字体
//! 在手机上只有「跟随系统」。

#[cfg(not(target_os = "android"))]
use std::collections::HashSet;

use crate::error::AppError;

/// 列出本机已安装的字体家族名（已去重，**未排序** —— 前端按本地化排序，中文按拼音）。
///
/// 返回的是 CSS 能直接用的家族名（Typographic Family / Family Name），不是注册表值名那种
/// 带 `Bold` / `(TrueType)` 后缀的写法；一个字体文件里的中英文家族名都会返回。
#[tauri::command]
pub async fn list_system_font_families() -> Result<Vec<String>, AppError> {
    #[cfg(not(target_os = "android"))]
    {
        // 扫整个字体目录是阻塞 IO（几百个文件），别占着异步运行时的工作线程。
        tauri::async_runtime::spawn_blocking(collect_system_font_families)
            .await
            .map_err(|e| AppError::Other(format!("枚举本机字体失败：{e}")))
    }
    #[cfg(target_os = "android")]
    {
        Ok(Vec::new())
    }
}

/// 扫系统字体目录并收集家族名。Windows 上是 `%SYSTEMROOT%\Fonts` 加用户字体目录
/// （`AppData\Local|Roaming\Microsoft\Windows\Fonts`，用户自己装的字体在这里）。
#[cfg(not(target_os = "android"))]
fn collect_system_font_families() -> Vec<String> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();

    let mut seen: HashSet<String> = HashSet::new();
    let mut names: Vec<String> = Vec::new();
    for face in db.faces() {
        // `families` 是 (名字, 语言) 对，第一个总是 en-US（字体里有的话）。
        for (name, _language) in &face.families {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            // CSS 字体名大小写不敏感：按小写去重，保留第一次见到的写法。
            if seen.insert(trimmed.to_lowercase()) {
                names.push(trimmed.to_string());
            }
        }
    }
    names
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    /// 真机上至少能扫到系统自带字体；扫不到说明 fontdb 的目录约定在这台机器上失效了
    /// （或测试跑在没有任何字体的容器里），值得当场知道。
    #[test]
    fn system_fonts_are_discoverable() {
        let names = collect_system_font_families();
        assert!(
            !names.is_empty(),
            "一台装了字体的机器上不该扫不到任何字体家族"
        );
        // 去重按小写：列表里不该出现只有大小写不同的两个名字。
        let mut lowered: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
        lowered.sort();
        let before = lowered.len();
        lowered.dedup();
        assert_eq!(before, lowered.len(), "家族名列表里有大小写不同的重复项");
    }
}
