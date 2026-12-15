//! Localization plugin.
//!
//! Owns the active locale and all translation catalogs. Built-in catalogs cover
//! the shell, command palette, plugin metadata and the AI panel. Plugins can add
//! their own domain at runtime:
//!
//! ```ignore
//! let i18n = ctx.require::<I18n>(services::I18N)?;
//! let handle = i18n.register_pairs("my-plugin", "zh-CN", &[("Ready", "就绪")]);
//! ctx.effect("my-plugin translations", move || i18n.unregister(handle));
//! ```

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use xcord_cordis::{Context, Plugin, PluginMeta, Result};
use xcord_plugin_api::{services, I18n, LocaleInfo, LocalizationService, Sessions};

const ZH_CN: &str = "zh-CN";
const EN_US: &str = "en-US";

#[derive(Clone)]
pub struct I18nPlugin;

impl Plugin for I18nPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta::new("i18n", "Localization")
            .description("Locale catalogs shared by the shell and plugins")
            .author("xcord")
            .capabilities(&["localization", "i18n"])
    }

    fn inject(&self) -> &'static [&'static str] {
        &[services::SESSIONS]
    }

    fn apply(&self, ctx: Context, _config: serde_json::Value) -> Result<()> {
        let sessions = (*ctx.require::<Sessions>(services::SESSIONS)?).clone();
        let configured = sessions.settings().language;
        let locale = normalize_locale(&configured);
        let state = Rc::new(LocalizationState::new(locale));
        state.load_builtins();
        ctx.provide(services::I18N, I18n(state))?;
        Ok(())
    }
}

fn normalize_locale(locale: &str) -> String {
    let lower = locale.trim().to_ascii_lowercase();
    if lower.starts_with("en") {
        EN_US.into()
    } else {
        ZH_CN.into()
    }
}

struct LocalizationState {
    locale: RefCell<String>,
    catalogs: RefCell<HashMap<(String, String), BTreeMap<String, String>>>,
    registrations: RefCell<HashMap<u64, (String, String, Vec<String>)>>,
    next_handle: Cell<u64>,
}

impl LocalizationState {
    fn new(locale: String) -> Self {
        Self {
            locale: RefCell::new(normalize_locale(&locale)),
            catalogs: RefCell::new(HashMap::new()),
            registrations: RefCell::new(HashMap::new()),
            next_handle: Cell::new(0),
        }
    }

    fn load_builtins(&self) {
        self.register_pairs("app", ZH_CN, APP_ZH);
        self.register_pairs("commands", ZH_CN, COMMANDS_ZH);
        self.register_pairs("categories", ZH_CN, CATEGORIES_ZH);
        self.register_pairs("plugin", ZH_CN, PLUGINS_ZH);
        self.register_pairs("status", ZH_CN, STATUS_ZH);
    }
}

impl LocalizationService for LocalizationState {
    fn current_locale(&self) -> String {
        self.locale.borrow().clone()
    }

    fn set_locale(&self, locale: &str) -> std::result::Result<(), String> {
        let normalized = normalize_locale(locale);
        if !matches!(normalized.as_str(), ZH_CN | EN_US) {
            return Err(format!("unsupported locale `{locale}`"));
        }
        *self.locale.borrow_mut() = normalized;
        Ok(())
    }

    fn available_locales(&self) -> Vec<LocaleInfo> {
        vec![
            LocaleInfo {
                id: ZH_CN.into(),
                name: "中文（简体）".into(),
            },
            LocaleInfo {
                id: EN_US.into(),
                name: "English".into(),
            },
        ]
    }

    fn register(&self, domain: &str, locale: &str, entries: BTreeMap<String, String>) -> u64 {
        let domain = domain.to_string();
        let locale = normalize_locale(locale);
        let keys = entries.keys().cloned().collect::<Vec<_>>();
        let mut catalogs = self.catalogs.borrow_mut();
        let catalog = catalogs
            .entry((domain.clone(), locale.clone()))
            .or_default();
        for (key, value) in entries {
            catalog.insert(key, value);
        }
        let mut registrations = self.registrations.borrow_mut();
        let handle = self.next_handle.get() + 1;
        self.next_handle.set(handle);
        registrations.insert(handle, (domain, locale, keys));
        handle
    }

    fn unregister(&self, handle: u64) {
        let Some((domain, locale, keys)) = self.registrations.borrow_mut().remove(&handle) else {
            return;
        };
        let mut catalogs = self.catalogs.borrow_mut();
        if let Some(catalog) = catalogs.get_mut(&(domain, locale)) {
            for key in keys {
                catalog.remove(&key);
            }
        }
    }

    fn translate(&self, domain: &str, key: &str) -> Option<String> {
        let current = self.locale.borrow().clone();
        let catalogs = self.catalogs.borrow();
        for locale in [current.as_str(), EN_US, ZH_CN] {
            if let Some(value) = catalogs
                .get(&(domain.to_string(), locale.to_string()))
                .and_then(|catalog| catalog.get(key))
            {
                return Some(value.clone());
            }
            if locale == current.as_str() && current == EN_US {
                // English uses the source key first; don't fall through to
                // Chinese for a missing English string.
                return None;
            }
        }
        None
    }
}

const APP_ZH: &[(&str, &str)] = &[
    ("AI", "AI"),
    ("Palette", "命令面板"),
    ("Plugins", "插件"),
    ("Settings", "设置"),
    ("New chat", "新对话"),
    ("History", "历史"),
    ("Stop", "停止"),
    ("Command history", "命令历史"),
    ("All terminals", "全部终端"),
    ("Command history limit", "命令历史最大条数"),
    ("Uses", "使用次数"),
    ("Last used", "最近使用"),
    ("Decoding Base64 file…", "正在解码 Base64 文件…"),
    (
        "Maximum saved commands per terminal.",
        "每个终端最多保存的命令条数。",
    ),
    ("Search command history", "搜索命令历史"),
    ("No matching commands.", "没有匹配的命令。"),
    (
        "Submitted commands will appear here.",
        "提交过的命令会显示在这里。",
    ),
    ("Open a terminal first.", "请先打开一个终端。"),
    ("Clear", "清空"),
    ("Log retention (days)", "日志保存天数"),
    (
        "Daily and 5 MB rotation; older files are deleted.",
        "按天和 5 MB 轮转；超过保存天数的文件会被删除。",
    ),
    ("Import / Export", "导入导出"),
    ("Import / Export Connections", "导入 / 导出连接"),
    ("Export YAML", "导出 YAML"),
    ("Import YAML", "导入 YAML"),
    ("Import Xshell", "导入 Xshell"),
    ("Export Xshell", "导出 Xshell"),
    ("Choose an import or export mode.", "选择导入或导出方式。"),
    (
        "YAML contains plaintext passwords; keep the exported file safe. Xshell 5/6 SID+RC4 passwords are supported; Xshell 7+ master-password passwords may not decrypt.",
        "YAML 会包含密码明文，请妥善保管导出文件。Xshell 导入支持 5/6 的 SID+RC4 加密密码；Xshell 7+ 主密码保护的密码可能无法解密。",
    ),
    ("Edit with AI", "AI 编辑"),
    (
        "Reveal completed downloads in the file manager",
        "下载完成后在文件浏览器中显示",
    ),
    ("Search sessions", "搜索会话"),
    ("Send a command to the active session…", "向当前会话发送命令…"),
    ("Ask about this session…", "询问当前会话…"),
    ("New session", "新建会话"),
    ("New group", "新建分组"),
    ("New tab group", "新建标签分组"),
    ("Tab group created: {name}", "已创建标签分组：{name}"),
    ("Ungrouped", "未分组"),
    ("Rename group", "重命名分组"),
    ("Expand", "展开"),
    ("Collapse", "折叠"),
    ("Group renamed to {name}", "分组已重命名为：{name}"),
    ("A group with that name already exists.", "该分组名称已存在。"),
    ("Group name", "分组名称"),
    ("Create", "创建"),
    ("Move to group", "移动到分组"),
    ("Group name cannot be empty.", "分组名称不能为空。"),
    ("Group created: {name}", "已创建分组：{name}"),
    ("Edit session", "编辑会话"),
    ("SESSIONS", "会话"),
    (
        "No sessions match. Create one to get started.",
        "没有匹配的会话。新建一个开始使用。",
    ),
    ("edit", "编辑"),
    ("Duplicate", "复制会话"),
    ("{name} copy", "{name} 副本"),
    ("{name} copy {index}", "{name} 副本 {index}"),
    ("Copied session to {name}", "已复制为 {name}"),
    ("Ctrl+Shift+P palette", "Ctrl+Shift+P 命令面板"),
    ("ready", "就绪"),
    (
        "An SSH workspace where everything is a plugin.",
        "一切皆插件的 SSH 工作台。",
    ),
    (
        "SSH • terminal • compose • snippets • highlight • logging • themes",
        "SSH • 终端 • 编辑栏 • 片段 • 高亮 • 日志 • 主题",
    ),
    ("connect", "连接"),
    ("Command palette", "命令面板"),
    ("Manage plugins", "管理插件"),
    ("Type a command…", "输入命令…"),
    ("No matching commands.", "没有匹配的命令。"),
    (
        "↑↓ navigate · Enter run · Esc close",
        "↑↓ 选择 · Enter 执行 · Esc 关闭",
    ),
    (
        "Credentials are stored in the OS keychain, never in config.toml.",
        "凭据保存在系统钥匙串中，不会写入 config.toml。",
    ),
    ("Name", "名称"),
    ("Group", "分组"),
    ("Host", "主机"),
    ("Port", "端口"),
    ("User", "用户名"),
    ("Password", "密码"),
    ("Private key", "私钥"),
    ("Private key file", "私钥文件"),
    ("Browse…", "浏览…"),
    ("Key passphrase (optional)", "私钥口令（可选）"),
    ("Save password in keychain", "将密码保存到钥匙串"),
    ("Save passphrase in keychain", "将口令保存到钥匙串"),
    ("Log this session", "记录此会话日志"),
    (
        "Host keys are verified with trust-on-first-use.",
        "主机密钥采用首次使用信任（TOFU）校验。",
    ),
    ("Test connection", "测试连接"),
    ("Testing connection…", "正在测试连接…"),
    ("Cancel", "取消"),
    ("Save & connect", "保存并连接"),
    ("Save", "保存"),
    ("Reload", "重载"),
    ("core", "核心"),
    ("Language", "语言"),
    ("Theme", "主题"),
    ("Font size", "字体大小"),
    ("Copy on select", "选中即复制"),
    ("Compose bar", "编辑栏"),
    ("Strict host keys", "严格主机密钥"),
    ("Session logging", "会话日志"),
    ("Output highlighting", "输出高亮"),
    (
        "Changes apply live. Some plugin options need a plugin reload.",
        "更改会即时生效；部分插件选项需要重新加载插件。",
    ),
    (
        "Base URL must start with http:// or https://",
        "基础 URL 必须以 http:// 或 https:// 开头",
    ),
    ("Model is required.", "模型不能为空。"),
    (
        "Everything is a plugin. Unloading a service cascades to its dependents; effects run in reverse order.",
        "一切皆插件。卸载服务会级联卸载依赖它的插件，副作用按相反顺序执行。",
    ),
    ("Kernel diagnostics", "内核诊断"),
    (
        "Highlighter reload is live. Core plugins restart with the app.",
        "高亮器支持热重载；核心插件需要重启应用。",
    ),
    ("Reinitialize highlighter", "重新初始化高亮器"),
    ("Host is required.", "主机不能为空。"),
    (
        "Port must be a number between 1 and 65535.",
        "端口必须是 1-65535 之间的数字。",
    ),
    ("Choose a private key file.", "请选择私钥文件。"),
    ("This session needs a password.", "此会话需要密码。"),
    (
        "Enter a password to test this session.",
        "请输入密码后再测试连接。",
    ),
    ("No API key — open settings", "未配置 API Key — 打开设置"),
    ("AI Copilot", "AI 助手"),
    ("AI & MCP", "AI 与 MCP"),
    (
        "Ask the copilot to inspect a session, explain output, or run a fix with tools.",
        "让 AI 助手检查会话、解释输出，或使用工具执行修复。",
    ),
    ("Explain this terminal", "解释当前终端"),
    ("Why did the last command fail?", "上一条命令为什么失败？"),
    ("Summarize open tabs", "汇总当前标签页"),
    ("Terminal context", "终端上下文"),
    ("Copy", "复制"),
    ("Copy chat", "复制对话"),
    ("Selected message", "已选择消息"),
    ("Whole conversation", "整个对话"),
    ("Select files to send with rz", "选择要通过 rz 发送的文件"),
    ("List files", "列出文件"),
    ("Disk usage", "磁盘使用"),
    ("Tail syslog", "跟踪系统日志"),
    ("Sending files to remote rz…", "正在向远端 rz 发送文件…"),
    ("Conversation terminal", "对话终端"),
    (
        "Conversation terminal · {title}",
        "对话终端 · {title}",
    ),
    ("Follow active tab", "跟随活动标签"),
    ("No open terminals", "暂无打开的终端"),
    ("Writes allowed", "允许写入"),
    ("Writes blocked", "禁止写入"),
    ("Send", "发送"),
    ("Thinking…", "思考中…"),
    (
        "MCP server running · 12 tools",
        "MCP 服务运行中 · 12 个工具",
    ),
    (
        "Copy Claude/Cursor config",
        "复制 Claude/Cursor 配置",
    ),
    ("Base URL", "基础 URL"),
    ("Model", "模型"),
    ("API key", "API Key"),
    (
        "API key (a key is already stored)",
        "API Key（已保存）",
    ),
    ("Send terminal context", "发送终端上下文"),
    ("Allow terminal writes", "允许终端写入"),
    ("Clear stored key", "清除已保存的 Key"),
    (
        "Any OpenAI-compatible endpoint works. The key is stored in Windows Credential Manager.",
        "支持任意 OpenAI 兼容端点。Key 保存在系统凭据管理器中。",
    ),
    (
        "MCP speaks JSON-RPC on 127.0.0.1; the bridge reads mcp-token from the config directory.",
        "MCP 在 127.0.0.1 上使用 JSON-RPC；桥接程序从配置目录读取 mcp-token。",
    ),
    ("connected", "已连接"),
    ("connecting", "连接中"),
    ("closed", "已关闭"),
    ("failed", "连接失败"),
    ("No sessions yet.", "还没有会话。"),
    ("Sessions", "会话"),
    ("plugin-first SSH", "插件化 SSH"),
    ("Xcord — plugin-first SSH", "Xcord — 插件化 SSH"),
    ("Production web", "生产环境 Web"),
    ("Leave blank to use the keychain", "留空则使用钥匙串中的凭据"),
    ("Leave blank to keep the stored key", "留空则保留已保存的 Key"),
    ("no host key", "无主机密钥"),
    ("{count} plugins active", "{count} 个插件已启用"),
    ("v{version} · {state}", "v{version} · {state}"),
    (
        "{active} active / {total} registered",
        "{active} 个活动 / {total} 个已注册",
    ),
    ("{model} · MCP tools", "{model} · MCP 工具"),
    ("Endpoint: {url}", "端点：{url}"),
    (
        "Endpoint: {url} · token {token}",
        "端点：{url} · 令牌 {token}",
    ),
    (
        "MCP server running · {tools} tools",
        "MCP 服务运行中 · {tools} 个工具",
    ),
    (
        "MCP server unavailable: {error}",
        "MCP 服务不可用：{error}",
    ),
    (
        "Secret was not saved: {error}",
        "凭据未保存：{error}",
    ),
    ("Connecting to {endpoint}…", "正在连接 {endpoint}…"),
    ("Connecting…", "正在连接…"),
    ("Files", "文件"),
    ("File transfer", "文件传输"),
    ("All", "全选"),
    ("Clear", "清除"),
    (
        "Ctrl+click to select multiple",
        "Ctrl+单击可多选（macOS 用 Cmd）",
    ),
    ("Local", "本地"),
    ("Remote", "远程"),
    ("Local folder", "本地目录"),
    ("Upload", "上传"),
    ("Download", "下载"),
    ("Upload files…", "上传文件…"),
    ("Delete", "删除"),
    ("New folder", "新建文件夹"),
    ("Empty folder", "空文件夹"),
    ("Select a terminal tab first.", "请先选择终端标签页。"),
    (
        "Open a terminal session before using file transfer.",
        "使用文件传输前请先打开终端会话。",
    ),
    ("Select files to upload", "选择要上传的文件"),
    ("Connect to the server first.", "请先连接服务器。"),
    ("Enter the password for this session first.", "请先为会话输入密码。"),
    ("Folder name cannot be empty.", "文件夹名称不能为空。"),
    ("Quick commands", "快捷命令"),
    ("Quick bar", "快捷命令栏"),
    ("Manage", "管理"),
    ("No quick buttons yet.", "还没有快捷按钮。"),
    ("Command", "命令"),
    ("Automation script", "自动化脚本"),
    ("No automation scripts yet.", "还没有自动化脚本。"),
    ("Click a script, then Save.", "点击选择一个脚本，然后保存。"),
    ("Open automation", "打开自动化"),
    ("Select an automation script.", "请选择自动化脚本。"),
    ("Automation script not found.", "找不到自动化脚本。"),
    ("Missing script", "脚本已丢失"),
    ("Script file missing", "脚本文件不存在"),
    ("Fix the syntax error before running.", "请先修复语法错误再运行。"),
    ("Quick command bar", "快捷命令栏"),
    ("Action", "动作类型"),
    ("Automation", "自动化"),
    ("Open in new window", "在新窗口打开"),    ("Quick access", "快捷访问"),    ("Locate", "定位"),    (
        "Login script (runs after connect)",
        "登录脚本（连接成功后运行）",
    ),
    (
        "Commands: expect <text> [timeout_ms], send <text>, wait <ms>; other lines are sent as commands.",
        "命令：expect <文本> [超时毫秒]、send <文本>、wait <毫秒>；其他行会作为命令发送。",
    ),
    (
        "The script is stored in config.toml in plain text; avoid embedding secrets.",
        "脚本以明文保存在 config.toml 中，请避免写入敏感密码。",
    ),
    (
        "Login script finished for {name}.",
        "登录脚本执行完成：{name}。",
    ),
    (
        "Login script timed out waiting for {pattern}.",
        "登录脚本等待超时：{pattern}。",
    ),

    ("Session not found.", "找不到会话。"),

    ("Pin to Quick access", "固定到快捷访问"),
    ("Unpin from Quick access", "取消固定"),
    (
        "Right-click a session and pin it here.",
        "右键会话，然后固定到这里。",
    ),
    ("Pinned to Quick access.", "已固定到快捷访问。"),
    ("Removed from Quick access.", "已取消固定。"),

    ("Terminal tab not found.", "找不到终端标签页。"),
    (
        "Terminal opened in a new window. Drag it to another display.",
        "已在新窗口打开终端。可将窗口拖到另一块显示屏。",
    ),
    (
        "Terminal moved to a new window. Drag it to another display.",
        "终端已移到新窗口。可将窗口拖到另一块显示屏。",
    ),
    ("Close window", "关闭窗口"),
    ("Detached", "独立窗口"),
    ("Closed", "已关闭"),
    ("Terminal automation", "终端自动化"),
    ("New script", "新建脚本"),
    ("Refresh", "刷新"),
    ("Open folder", "打开目录"),
    ("Edit script", "编辑脚本"),
    ("Reload", "重新加载"),
    ("Run script", "运行脚本"),
    ("Stop script", "停止脚本"),
    ("Fullscreen", "全屏"),
    ("Exit fullscreen", "退出全屏"),
    ("Line", "行"),
    ("Column", "列"),
    ("Syntax help", "语法帮助"),
    ("Syntax check passed", "语法检查通过"),
    ("Syntax error", "语法错误"),
    ("Hide", "收起"),
    ("Show", "展开"),
    ("External editor", "外部编辑"),
    ("Edit external", "外部编辑"),
    ("Choose…", "选择…"),
    ("Choose editor program", "选择编辑器程序"),
    ("Custom", "自定义"),
    ("Target", "目标"),
    ("No scripts yet.", "暂无脚本。"),
    ("No script selected.", "未选择脚本。"),
    ("No active terminal", "无活动终端"),
    ("Script running", "脚本运行中"),
    ("Script succeeded", "脚本执行成功"),
    ("Script failed", "脚本执行失败"),
    ("Script stopped", "脚本已停止"),
    ("Idle", "空闲"),
    ("Logs", "日志"),
    ("Select a script first.", "请先选择脚本。"),
    ("Open a terminal tab first.", "请先打开终端标签页。"),
    (
        "Edit the .rhai file in an external editor, save, then Reload.",
        "使用外部编辑器修改 .rhai 文件，保存后点击重新加载。",
    ),
    ("Tab actions", "标签操作"),
    ("Group actions", "分组操作"),
    ("Close group", "关闭分组"),
    (
        "Closing this group also closes {count} tab(s).",
        "关闭分组将同时关闭 {count} 个标签页。",
    ),
    ("Close current", "关闭当前"),
    ("Close all", "关闭全部"),
    ("Close to the right", "关闭右侧"),
    ("Close to the left", "关闭左侧"),
    ("Create group", "创建分组"),
    ("Join group:", "加入分组："),
    ("Base64 file", "Base64 收文件"),
    ("Download folder", "下载文件夹"),
    ("Downloads folder", "默认 Downloads 文件夹"),
    ("Choose download folder", "选择下载文件夹"),
    (
        "Choose another folder after saving",
        "保存后选择其他文件夹",
    ),
    (
        "When enabled, the file is saved first and then moved to the folder you pick.",
        "启用后先保存到设置的文件夹，再移动到所选的文件夹。",
    ),
    (
        "Choose folder for the saved file",
        "选择保存文件的文件夹",
    ),
    ("File saved: {path}", "文件已保存：{path}"),
    ("File moved to: {path}", "文件已移动到：{path}"),
    (
        "Could not move saved file: {error}",
        "无法移动已保存文件：{error}",
    ),
    ("Base64 send", "Base64 发送"),
    ("Base64 file transfer", "Base64 文件传输"),
    ("Local file", "本地文件"),
    ("No file selected", "未选择文件"),
    ("Browse…", "浏览…"),
    ("Remote temp directory", "远程临时目录"),
    ("Destination file", "目的文件"),
    ("Select a file to send", "选择要传输的文件"),
    (
        "Open a terminal tab before sending a file.",
        "请先打开终端标签页再发送文件。",
    ),
    ("Choose the local file to send.", "请选择要传输的本地文件。"),
    (
        "Temporary directory and destination are required.",
        "临时目录和目的文件不能为空。",
    ),
    ("Reading local file…", "正在读取本地文件…"),
    ("Could not read local file: {error}", "读取本地文件失败：{error}"),
    ("Transferring…", "正在传输…"),
    ("Transferring… {percent}%", "正在传输… {percent}%"),
    ("Cancelling…", "正在取消…"),
    ("Transfer cancelled.", "已取消传输。"),
    (
        "The file is large ({size}). Base64 transfer may take a long time.",
        "文件较大（{size}），Base64 传输可能耗时较长。",
    ),
    (
        "The file is sent as Base64 through the terminal and decoded on the remote host.",
        "文件通过终端以 Base64 发送，并在远端解码。",
    ),
    ("Start transfer", "开始传输"),
    ("Base64 transfer complete: {path}", "Base64 传输完成：{path}"),
    (
        "Remote transfer failed with status {status}.",
        "远程传输失败，状态码：{status}。",
    ),
    ("Remote transfer timed out.", "远程传输超时。"),
    ("Base64 armed", "Base64 已开启"),
    (
        "Base64 capture armed. Run the next command.",
        "Base64 接收已开启，请执行下一条命令。",
    ),
    ("Base64 capture cancelled.", "已取消 Base64 接收。"),
    (
        "Open a terminal tab before enabling Base64 capture.",
        "请先打开终端标签页再开启 Base64 接收。",
    ),
    ("Base64 file saved: {path}", "Base64 文件已保存：{path}"),
    ("Base64 decode failed", "Base64 解析失败"),
    (
        "The command produced no output. Base64 parsing failed.",
        "命令没有输出，Base64 解析失败。",
    ),
    (
        "No Base64 text found in the command output.",
        "命令输出中未找到 Base64 文本。",
    ),
    ("Base64 data is invalid: {error}", "Base64 数据无效：{error}"),
    (
        "Could not save decoded file: {error}",
        "保存解码文件失败：{error}",
    ),
    ("Search quick commands", "搜索快捷命令"),
    ("Command", "命令"),
    ("Command (supports \\n, \\t, \\xNN)", "命令（支持 \\n、\\t、\\xNN）"),
    ("New", "新建"),
    ("Insert", "插入"),
    ("No quick commands yet.", "暂无快捷命令。"),
    (
        "Quick command name cannot be empty.",
        "快捷命令名称不能为空。",
    ),
    ("Quick command cannot be empty.", "快捷命令内容不能为空。"),
    ("Quick command saved: {name}", "已保存快捷命令：{name}"),
    ("Quick command deleted.", "已删除快捷命令。"),
    (
        "Escapes: \\n newline, \\t tab, \\e ESC, \\xNN byte, \\\\ backslash",
        "转义：\\n 换行、\\t 制表、\\e ESC、\\xNN 字节、\\\\ 反斜杠",
    ),
    ("Session no longer exists.", "会话已不存在。"),
    ("AI settings saved.", "AI 设置已保存。"),
    ("Stored AI API key removed.", "已清除保存的 AI API Key。"),
    (
        "Settings saved. Reload plugins to apply logging/highlighter changes.",
        "设置已保存。日志/高亮相关更改可能需要重新加载插件。",
    ),
    (
        "Enter the password for this session.",
        "请输入此会话的密码。",
    ),
    ("MCP server unavailable", "MCP 服务不可用"),
];

const COMMANDS_ZH: &[(&str, &str)] = &[
    ("ai.toggle", "切换 AI 助手"),
    ("ai.settings", "配置 AI 助手…"),
    ("ai.clear", "清空 AI 对话"),
    ("app.quit", "退出 Xcord"),
    ("tab.close", "关闭当前标签页"),
    ("tab.next", "下一个标签页"),
    ("tab.prev", "上一个标签页"),
    ("terminal.reconnect", "重新连接当前标签页"),
    ("terminal.clear", "清空当前终端"),
    ("session.new", "新建会话…"),
    ("session.edit", "编辑当前会话…"),
    ("palette.open", "打开命令面板"),
    ("plugins.open", "管理插件…"),
    ("settings.open", "打开设置…"),
    ("compose.focus", "聚焦编辑栏"),
];

const CATEGORIES_ZH: &[(&str, &str)] = &[
    ("AI", "AI"),
    ("Application", "应用"),
    ("Tabs", "标签页"),
    ("Terminal", "终端"),
    ("Sessions", "会话"),
    ("View", "视图"),
];

const PLUGINS_ZH: &[(&str, &str)] = &[
    ("ai.name", "AI 助手"),
    (
        "ai.description",
        "通过 OpenAI 兼容接口进行流式对话并调用 MCP 工具",
    ),
    ("commands.name", "命令注册表"),
    ("commands.description", "收集所有插件贡献的命令面板项"),
    ("highlights.name", "输出高亮器"),
    ("highlights.description", "使用正则规则为终端输出着色"),
    ("i18n.name", "本地化"),
    ("i18n.description", "界面与插件共享的语言目录"),
    ("logging.name", "会话日志"),
    (
        "logging.description",
        "将会话输出追加到每个标签页的日志文件",
    ),
    ("mcp.name", "MCP 服务"),
    (
        "mcp.description",
        "通过本地 JSON-RPC 向 AI 客户端提供 MCP 工具与资源",
    ),
    ("runtime.name", "I/O 运行时"),
    (
        "runtime.description",
        "Tokio 工作线程池与 UI PostOffice 桥接",
    ),
    ("sessions.name", "会话存储"),
    (
        "sessions.description",
        "TOML 工作区、配置、片段与系统钥匙串凭据",
    ),
    ("ssh.name", "SSH 传输"),
    (
        "ssh.description",
        "基于 russh 的 SSH-2 客户端，支持 TOFU 主机密钥校验",
    ),
    ("themes.name", "主题"),
    ("themes.description", "终端与界面共享的配色方案"),
    ("transports.name", "传输注册表"),
    ("transports.description", "连接提供者注册表"),
    ("workspace.name", "终端工作区"),
    ("workspace.description", "标签页、终端模拟与连接生命周期"),
];

const STATUS_ZH: &[(&str, &str)] = &[
    ("active", "活动"),
    ("pending", "等待中"),
    ("loading", "加载中"),
    ("failed", "失败"),
    ("unloaded", "已卸载"),
    ("unloading", "卸载中"),
    ("connected", "已连接"),
    ("connecting", "连接中"),
    ("closed", "已关闭"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_default_to_chinese_and_fall_back_to_english() {
        let state = Rc::new(LocalizationState::new(ZH_CN.into()));
        state.load_builtins();
        let i18n = I18n(state);
        assert_eq!(i18n.t("app", "New session"), "新建会话");
        assert_eq!(i18n.t("commands", "settings.open"), "打开设置…");
        assert_eq!(i18n.t("plugin", "ssh.name"), "SSH 传输");

        i18n.set_locale(EN_US).unwrap();
        assert_eq!(i18n.t("app", "New session"), "New session");
        assert_eq!(i18n.t("commands", "settings.open"), "settings.open");
    }

    #[test]
    fn plugin_domains_register_and_unregister() {
        let state = Rc::new(LocalizationState::new(ZH_CN.into()));
        state.load_builtins();
        let i18n = I18n(state);
        let handle = i18n.register_pairs("demo", ZH_CN, &[("Hello", "你好")]);
        assert_eq!(i18n.t("demo", "Hello"), "你好");
        i18n.unregister(handle);
        assert_eq!(i18n.t("demo", "Hello"), "Hello");
    }
}
