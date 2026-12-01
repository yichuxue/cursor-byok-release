//! Built-in domestic & coding provider presets (`shared/utils/modelPresets.ts`).
use cursor_server::model::{ModelType, OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT};

pub const DEFAULT_CLAUDE_HEADERS_JSON: &str = r#"{
  "User-Agent": "claude-cli/2.1.177 (external, cli)",
  "anthropic-beta": "claude-code-20250219,context-1m-2025-08-07,interleaved-thinking-2025-05-14,redact-thinking-2026-02-12,context-management-2025-06-27,prompt-caching-scope-2026-01-05,mid-conversation-system-2026-04-07,effort-2025-11-24"
}"#;

#[derive(Clone, Copy, Debug)]
pub struct ModelPresetEntry {
    pub model_id: &'static str,
    pub display_name: &'static str,
    pub context_window_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct ModelPresetEndpoint {
    pub base_url: &'static str,
    pub use_full_url: bool,
    pub openai_endpoint: &'static str,
    pub enable_claude_headers: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ModelPreset {
    pub key: &'static str,
    pub name: &'static str,
    pub icon_asset: &'static str,
    pub key_hint: &'static str,
    pub anthropic: ModelPresetEndpoint,
    pub openai: ModelPresetEndpoint,
    pub models: &'static [ModelPresetEntry],
}

impl ModelPreset {
    pub fn endpoint_for(&self, model_type: ModelType) -> ModelPresetEndpoint {
        match model_type {
            ModelType::Anthropic => self.anthropic,
            ModelType::OpenAi => self.openai,
        }
    }
}

const fn anthropic_ep(base_url: &'static str) -> ModelPresetEndpoint {
    ModelPresetEndpoint {
        base_url,
        use_full_url: false,
        openai_endpoint: "",
        enable_claude_headers: true,
    }
}

const fn openai_chat_ep(base_url: &'static str) -> ModelPresetEndpoint {
    ModelPresetEndpoint {
        base_url,
        use_full_url: false,
        openai_endpoint: OPENAI_CHAT_ENDPOINT,
        enable_claude_headers: false,
    }
}

const fn openai_full_ep(url: &'static str) -> ModelPresetEndpoint {
    ModelPresetEndpoint {
        base_url: url,
        use_full_url: true,
        openai_endpoint: OPENAI_CHAT_ENDPOINT,
        enable_claude_headers: false,
    }
}

pub static MODEL_PRESETS: &[ModelPreset] = &[
    ModelPreset {
        key: "zhipu",
        name: "智谱 GLM",
        icon_asset: "provider-icons/zhipu.svg",
        key_hint: "bigmodel.cn → GLM Coding Plan → API Key（套餐 Key 与普通 Key 不通用）",
        anthropic: anthropic_ep("https://open.bigmodel.cn/api/anthropic"),
        openai: openai_full_ep("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"),
        models: &[
            ModelPresetEntry {
                model_id: "glm-5.3",
                display_name: "GLM 5.3",
                context_window_tokens: Some(1_000_000),
                max_output_tokens: Some(65_536),
            },
            ModelPresetEntry {
                model_id: "glm-5.2",
                display_name: "GLM 5.2",
                context_window_tokens: Some(200_000),
                max_output_tokens: Some(32_768),
            },
            ModelPresetEntry {
                model_id: "glm-4.7",
                display_name: "GLM 4.7",
                context_window_tokens: Some(200_000),
                max_output_tokens: Some(32_768),
            },
        ],
    },
    ModelPreset {
        key: "kimi",
        name: "Kimi (Moonshot)",
        icon_asset: "provider-icons/kimi.svg",
        key_hint: "Kimi Code 编程套餐页获取 API Key（api.kimi.com/coding 端点）",
        anthropic: anthropic_ep("https://api.kimi.com/coding"),
        openai: openai_chat_ep("https://api.kimi.com/coding"),
        models: &[
            ModelPresetEntry {
                model_id: "k3",
                display_name: "Kimi K3",
                context_window_tokens: Some(1_048_576),
                max_output_tokens: Some(65_536),
            },
            ModelPresetEntry {
                model_id: "kimi-for-coding",
                display_name: "K2.7 Coding",
                context_window_tokens: Some(262_144),
                max_output_tokens: Some(32_768),
            },
        ],
    },
    ModelPreset {
        key: "deepseek",
        name: "DeepSeek",
        icon_asset: "provider-icons/deepseek.svg",
        key_hint: "platform.deepseek.com → API Keys",
        anthropic: anthropic_ep("https://api.deepseek.com/anthropic"),
        openai: openai_chat_ep("https://api.deepseek.com"),
        models: &[
            ModelPresetEntry {
                model_id: "deepseek-v4-pro",
                display_name: "DeepSeek V4 Pro",
                context_window_tokens: Some(1_000_000),
                max_output_tokens: Some(65_536),
            },
            ModelPresetEntry {
                model_id: "deepseek-v4-flash",
                display_name: "DeepSeek V4 Flash",
                context_window_tokens: Some(1_000_000),
                max_output_tokens: None,
            },
        ],
    },
    ModelPreset {
        key: "volcengine",
        name: "火山引擎方舟",
        icon_asset: "provider-icons/huoshan.png",
        key_hint: "火山方舟 Coding Plan（ark-code-latest 路由多款代码模型）",
        anthropic: anthropic_ep("https://ark.cn-beijing.volces.com/api/coding"),
        openai: openai_full_ep("https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions"),
        models: &[ModelPresetEntry {
            model_id: "ark-code-latest",
            display_name: "Ark Code Latest",
            context_window_tokens: Some(256_000),
            max_output_tokens: Some(32_768),
        }],
    },
    ModelPreset {
        key: "minimax",
        name: "MiniMax",
        icon_asset: "provider-icons/minimax.svg",
        key_hint: "platform.minimaxi.com → 订阅 Coding Plan → API Key",
        anthropic: anthropic_ep("https://api.minimaxi.com/anthropic"),
        openai: ModelPresetEndpoint {
            base_url: "https://api.minimaxi.com",
            use_full_url: false,
            openai_endpoint: OPENAI_RESPONSES_ENDPOINT,
            enable_claude_headers: false,
        },
        models: &[
            ModelPresetEntry {
                model_id: "MiniMax-M3",
                display_name: "MiniMax M3",
                context_window_tokens: Some(1_000_000),
                max_output_tokens: Some(65_536),
            },
            ModelPresetEntry {
                model_id: "MiniMax-M2.7",
                display_name: "MiniMax M2.7",
                context_window_tokens: Some(205_000),
                max_output_tokens: Some(32_768),
            },
        ],
    },
];
