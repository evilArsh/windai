use super::AdapterType;
use strum::{AsRefStr, EnumString, VariantArray};

/// Built-in provider IDs persisted in model files and exposed to request rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, AsRefStr, EnumString, VariantArray)]
pub enum Provider {
    #[strum(serialize = "openai")]
    OpenAI,
    #[strum(serialize = "deepseek")]
    DeepSeek,
    #[strum(serialize = "qwen")]
    Qwen,
    #[strum(serialize = "kimi")]
    Kimi,
    #[strum(serialize = "zhipu")]
    Zhipu,
    #[strum(serialize = "minimax")]
    MiniMax,
    #[strum(serialize = "xiaomi_mimo")]
    XiaomiMiMo,
    #[strum(serialize = "volcengine_ark")]
    VolcengineArk,
    #[strum(serialize = "baidu_qianfan")]
    BaiduQianfan,
    #[strum(serialize = "tencent_tokenhub")]
    TencentTokenHub,
    #[strum(serialize = "huawei_maas")]
    HuaweiMaaS,
    #[strum(serialize = "iflytek_spark")]
    IFlytekSpark,
    #[strum(serialize = "siliconflow")]
    SiliconFlow,
}

pub const PROVIDERS: &[Provider] = Provider::VARIANTS;

pub struct ProviderPreset {
    pub name: &'static str,
    pub responses: Option<&'static str>,
    pub completion: &'static str,
}

impl ProviderPreset {
    const fn shared(name: &'static str, url: &'static str) -> Self {
        Self {
            name,
            responses: Some(url),
            completion: url,
        }
    }

    pub fn url(&self, adapter: AdapterType) -> Option<&'static str> {
        match adapter {
            AdapterType::OpenAIResponses => self.responses,
            AdapterType::OpenAICompletion => Some(self.completion),
            AdapterType::DeepSeekOcr => None,
        }
    }
}

impl Provider {
    pub const fn preset(self) -> ProviderPreset {
        use Provider::*;
        match self {
            OpenAI => ProviderPreset::shared("OpenAI", "https://api.openai.com/v1"),
            DeepSeek => ProviderPreset::shared("DeepSeek", "https://api.deepseek.com"),
            Qwen => {
                ProviderPreset::shared("Qwen", "https://dashscope.aliyuncs.com/compatible-mode/v1")
            }
            Kimi => ProviderPreset::shared("Kimi", "https://api.moonshot.cn/v1"),
            Zhipu => ProviderPreset {
                name: "Zhipu",
                responses: Some("https://open.bigmodel.cn/api/v1"),
                completion: "https://open.bigmodel.cn/api/paas/v4",
            },
            MiniMax => ProviderPreset::shared("MiniMax", "https://api.minimax.cn/v1"),
            XiaomiMiMo => ProviderPreset::shared("Xiaomi MiMo", "https://api.xiaomimimo.com/v1"),
            VolcengineArk => {
                ProviderPreset::shared("Volcengine Ark", "https://ark.cn-beijing.volces.com/api/v3")
            }
            BaiduQianfan => {
                ProviderPreset::shared("Baidu Qianfan", "https://qianfan.baidubce.com/v2")
            }
            TencentTokenHub => {
                ProviderPreset::shared("Tencent TokenHub", "https://tokenhub.tencentmaas.com/v1")
            }
            HuaweiMaaS => {
                ProviderPreset::shared("Huawei MaaS", "https://api.modelarts-maas.com/v1")
            }
            IFlytekSpark => ProviderPreset {
                name: "iFlytek Spark",
                responses: Some("https://maas-api.cn-huabei-1.xf-yun.com/v1"),
                completion: "https://maas-api.cn-huabei-1.xf-yun.com/v2",
            },
            SiliconFlow => ProviderPreset {
                name: "SiliconFlow",
                responses: None,
                completion: "https://api.siliconflow.cn/v1",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PROVIDERS, Provider};
    use std::collections::HashSet;
    use utils::name::is_name;

    #[test]
    fn preset_ids_are_unique_and_round_trip() {
        let mut seen = HashSet::new();
        for provider in PROVIDERS {
            let id = provider.as_ref();
            assert!(is_name(id) && seen.insert(id), "{id}");
            assert_eq!(id.parse::<Provider>().unwrap(), *provider);
        }
    }
}
