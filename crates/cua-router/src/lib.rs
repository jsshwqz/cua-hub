//! Rule-based routing between engines.
//!
//! Phase 1 ships a deliberately simple router: it selects the engine that is
//! most likely to succeed and records why, so later phases can replace the
//! rules with a learned or model-driven policy without touching callers.

use cua_core::EngineKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub kind: EngineKind,
    /// Engines to try, in order, if the primary is unavailable.
    pub fallbacks: Vec<EngineKind>,
    pub reason: String,
}

pub trait Router: Send + Sync {
    fn route(&self, task: &str) -> RoutingDecision;
}

/// Keyword/pattern router.
#[derive(Debug, Default)]
pub struct RuleRouter {
    forced: Option<EngineKind>,
}

impl RuleRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn forced(kind: EngineKind) -> Self {
        Self { forced: Some(kind) }
    }
}

impl Router for RuleRouter {
    fn route(&self, task: &str) -> RoutingDecision {
        if let Some(kind) = self.forced {
            return RoutingDecision {
                kind,
                fallbacks: vec![],
                reason: "engine forced by caller".into(),
            };
        }

        let t = task.to_ascii_lowercase();

        // Deterministic shell work is cheapest through the code engine.
        let code_hints = [
            "shell",
            "bash",
            "powershell",
            "cmd.exe",
            "run command",
            "执行命令",
            "命令行",
            "脚本",
            "script",
            "磁盘空间",
            "剩余空间",
            "内存占用",
            "进程列表",
            "系统信息",
            "环境变量",
            "disk space",
            "memory usage",
        ];
        // Browser-only work benefits from DOM access.
        let browser_hints = [
            "http://",
            "https://",
            "浏览器",
            "browser",
            "网页",
            "website",
            "url",
        ];
        // Narrow accessibility / UI automation hints.
        let access_hints = ["无障碍", "accessibility", "uia", "at-spi", "控件"];
        // Pixel/canvas/game workloads that genuinely require Vision first.
        let vision_hints = [
            "canvas",
            "画布",
            "画图",
            "游戏",
            "game",
            "像素",
            "pixel",
            "photoshop",
            "blender",
            "opengl",
            "directx",
            "看图",
            "截图识别",
        ];

        if code_hints.iter().any(|h| t.contains(h)) {
            return RoutingDecision {
                kind: EngineKind::Code,
                fallbacks: vec![EngineKind::Vision],
                reason: "task looks like deterministic shell work".into(),
            };
        }
        if browser_hints.iter().any(|h| t.contains(h)) {
            return RoutingDecision {
                kind: EngineKind::Browser,
                fallbacks: vec![EngineKind::Vision],
                reason: "task mentions a browser or URL".into(),
            };
        }
        if access_hints.iter().any(|h| t.contains(h)) {
            return RoutingDecision {
                kind: EngineKind::Access,
                fallbacks: vec![EngineKind::Vision],
                reason: "task mentions accessibility or UI controls".into(),
            };
        }
        if vision_hints.iter().any(|h| t.contains(h)) {
            return RoutingDecision {
                kind: EngineKind::Vision,
                fallbacks: vec![EngineKind::Access],
                reason: "task mentions canvas, game, or pixel-only UI".into(),
            };
        }

        RoutingDecision {
            kind: EngineKind::Access,
            fallbacks: vec![EngineKind::Vision],
            reason: "default: text-first accessibility tree with vision fallback".into(),
        }
    }
}

/// Zero-LLM deterministic action shortcut compiled in < 2ms.
/// Always passes through `cua_core::policy::confirm` before execution.
#[derive(Debug, Clone, PartialEq)]
pub struct InstantMacro {
    pub name: &'static str,
    pub actions: Vec<cua_core::Action>,
}

/// High-frequency CN/EN grammar short-circuit for routine scroll, paging,
/// zoom, window switching, undo/redo, and browser navigation.
///
/// Returns `None` for complex, ambiguous, or destructive instructions so they
/// continue through normal routing / LLM planning.
pub fn try_instant_macro(input: &str) -> Option<InstantMacro> {
    let raw = input.trim();
    if raw.is_empty() || raw.chars().count() > 48 {
        return None;
    }
    let t = raw.to_ascii_lowercase();

    // Never short-circuit anything carrying destructive or payment semantics.
    let forbidden = [
        "delete",
        "remove",
        "format",
        "pay",
        "submit",
        "send",
        "buy",
        "删除",
        "清空",
        "格式化",
        "支付",
        "付款",
        "提交",
        "发送",
        "购买",
    ];
    if forbidden.iter().any(|w| t.contains(w)) {
        return None;
    }

    let key = |combo: &str| cua_core::Action::Key {
        combo: combo.to_string(),
    };
    let scroll = |dy: i32| cua_core::Action::Scroll {
        at: cua_core::Point::new(0, 0),
        dx: 0,
        dy,
    };

    if matches!(
        t.as_str(),
        "向下滚动" | "往下滚" | "往下滚动" | "向下滚" | "scroll down"
    ) {
        return Some(InstantMacro {
            name: "scroll_down",
            actions: vec![scroll(-480)],
        });
    }
    if matches!(
        t.as_str(),
        "向上滚动" | "往上滚" | "往上滚动" | "向上滚" | "scroll up"
    ) {
        return Some(InstantMacro {
            name: "scroll_up",
            actions: vec![scroll(480)],
        });
    }
    if matches!(
        t.as_str(),
        "下一页" | "向下翻页" | "翻页" | "page down" | "pgdn"
    ) {
        return Some(InstantMacro {
            name: "page_down",
            actions: vec![key("PageDown")],
        });
    }
    if matches!(t.as_str(), "上一页" | "向上翻页" | "page up" | "pgup") {
        return Some(InstantMacro {
            name: "page_up",
            actions: vec![key("PageUp")],
        });
    }
    if matches!(t.as_str(), "放大" | "放大页面" | "zoom in") {
        return Some(InstantMacro {
            name: "zoom_in",
            actions: vec![key("ctrl+equal")],
        });
    }
    if matches!(t.as_str(), "缩小" | "缩小页面" | "zoom out") {
        return Some(InstantMacro {
            name: "zoom_out",
            actions: vec![key("ctrl+minus")],
        });
    }
    if matches!(t.as_str(), "重置缩放" | "恢复缩放" | "reset zoom") {
        return Some(InstantMacro {
            name: "zoom_reset",
            actions: vec![key("ctrl+0")],
        });
    }
    if matches!(
        t.as_str(),
        "切换窗口" | "下一个窗口" | "switch window" | "alt+tab"
    ) {
        return Some(InstantMacro {
            name: "switch_window",
            actions: vec![key("alt+Tab")],
        });
    }
    if matches!(t.as_str(), "撤销" | "撤回" | "undo") {
        return Some(InstantMacro {
            name: "undo",
            actions: vec![key("ctrl+z")],
        });
    }
    if matches!(t.as_str(), "重做" | "恢复" | "redo") {
        return Some(InstantMacro {
            name: "redo",
            actions: vec![key("ctrl+y")],
        });
    }
    if matches!(
        t.as_str(),
        "刷新" | "刷新页面" | "刷新网页" | "refresh" | "reload"
    ) {
        return Some(InstantMacro {
            name: "browser_refresh",
            actions: vec![key("F5")],
        });
    }
    if matches!(t.as_str(), "后退" | "返回上一页" | "go back" | "back") {
        return Some(InstantMacro {
            name: "browser_back",
            actions: vec![key("alt+Left")],
        });
    }
    if matches!(t.as_str(), "前进" | "go forward" | "forward") {
        return Some(InstantMacro {
            name: "browser_forward",
            actions: vec![key("alt+Right")],
        });
    }
    if matches!(
        t.as_str(),
        "新建标签页" | "新标签页" | "new tab" | "open new tab"
    ) {
        return Some(InstantMacro {
            name: "browser_new_tab",
            actions: vec![key("ctrl+t")],
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_macro_matches_high_freq_cn_en_and_rejects_destructive() {
        let m1 = try_instant_macro("向下滚动").expect("scroll down");
        assert_eq!(m1.name, "scroll_down");
        assert_eq!(m1.actions.len(), 1);

        let m2 = try_instant_macro("Switch Window").expect("switch window");
        assert_eq!(m2.name, "switch_window");

        let m3 = try_instant_macro("新建标签页").expect("new tab");
        assert_eq!(m3.name, "browser_new_tab");

        let m4 = try_instant_macro("reload").expect("reload");
        assert_eq!(m4.name, "browser_refresh");

        // Complex or destructive prompts must never short-circuit.
        assert!(try_instant_macro("删除当前文件并清空回收站").is_none());
        assert!(try_instant_macro("打开浏览器搜索 Rust 教程").is_none());
    }

    #[test]
    fn browser_task_routes_to_browser() {
        let d = RuleRouter::new().route("打开 https://example.com 截图");
        assert_eq!(d.kind, EngineKind::Browser);
    }

    #[test]
    fn shell_task_routes_to_code() {
        let d = RuleRouter::new().route("用 powershell 查看磁盘空间");
        assert_eq!(d.kind, EngineKind::Code);
    }

    #[test]
    fn system_info_routes_to_code() {
        let d = RuleRouter::new().route("查看 C 盘剩余空间");
        assert_eq!(d.kind, EngineKind::Code);
    }

    #[test]
    fn generic_task_routes_to_access() {
        let d = RuleRouter::new().route("打开记事本输入 hello");
        assert_eq!(d.kind, EngineKind::Access);
        assert_eq!(d.fallbacks, vec![EngineKind::Vision]);
    }

    #[test]
    fn canvas_or_game_task_routes_to_vision() {
        let d1 = RuleRouter::new().route("在画布上绘制一个红色矩形");
        assert_eq!(d1.kind, EngineKind::Vision);
        let d2 = RuleRouter::new().route("play the pixel game and click start");
        assert_eq!(d2.kind, EngineKind::Vision);
    }

    #[test]
    fn access_task_routes_to_access() {
        let d1 = RuleRouter::new().route("通过无障碍接口点击确定按钮");
        assert_eq!(d1.kind, EngineKind::Access);
        assert_eq!(d1.fallbacks, vec![EngineKind::Vision]);

        let d2 = RuleRouter::new().route("inspect elements using uia accessibility");
        assert_eq!(d2.kind, EngineKind::Access);
        assert_eq!(d2.fallbacks, vec![EngineKind::Vision]);

        let d3 = RuleRouter::new().route("使用 at-spi 查找窗口控件");
        assert_eq!(d3.kind, EngineKind::Access);
        assert_eq!(d3.fallbacks, vec![EngineKind::Vision]);
    }

    #[test]
    fn code_and_browser_hints_outrank_access() {
        // Browser hint takes priority over access hint
        let db = RuleRouter::new().route("打开浏览器查看无障碍控件");
        assert_eq!(db.kind, EngineKind::Browser);
        assert_eq!(db.fallbacks, vec![EngineKind::Vision]);

        // Code hint takes priority over access hint
        let dc = RuleRouter::new().route("用 powershell 检查控件状态");
        assert_eq!(dc.kind, EngineKind::Code);
        assert_eq!(dc.fallbacks, vec![EngineKind::Vision]);
    }

    #[test]
    fn forced_engine_wins() {
        let d = RuleRouter::forced(EngineKind::Vision).route("打开浏览器");
        assert_eq!(d.kind, EngineKind::Vision);
        assert!(d.fallbacks.is_empty());

        let d_access = RuleRouter::forced(EngineKind::Vision).route("读取无障碍控件");
        assert_eq!(d_access.kind, EngineKind::Vision);
        assert!(d_access.fallbacks.is_empty());
    }
}
