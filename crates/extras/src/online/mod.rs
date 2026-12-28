//! Online translation engines, ported from `OnlineTranslator.kt` and
//! `OnlineEngines.kt` using synchronous `ureq` (no tokio runtime).

mod engines;
mod translator;

pub use engines::{
    DEFAULT_API_BASE, DEFAULT_PROMPT_EN, DEFAULT_PROMPT_ZH, DEEPSEEK_API_BASE,
    DEEPSEEK_FLASH, DEEPSEEK_MODELS, DEEPSEEK_PRO, Engine, EngineStore, ID_DEEPSEEK,
    ID_INDEX, INDEX_MODELS, MODEL_2B, MODEL_35B, MODEL_9B, MODEL_NAILONG,
    default_api_base_for, default_model_for, default_prompt, models_for,
};
pub use translator::{Translator, build_prompt, strip_think};
