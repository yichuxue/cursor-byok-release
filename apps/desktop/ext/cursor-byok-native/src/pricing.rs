use cursor_server::store::{ModelPricing as StoredPricing, TokenPricingSettings};
use nsh_core::prelude::*;

use crate::runtime::Runtime;

const UNAVAILABLE: &str = "model pricing unavailable";
const INVALID_PRICE: &str = "invalid model price";

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct ModelPricingSnapshot {
    pub model_override: Option<ModelPricing>,
    pub inherited: ModelPricing,
}

#[derive(JsObject, Debug, Default, PartialEq, Eq)]
pub struct ModelPricing {
    pub mode: String,
    pub input_per_million: String,
    pub output_per_million: String,
    pub cache_read_per_million: String,
    pub cache_write_per_million: String,
}

fn price(text: &str) -> Result<f64, &'static str> {
    if !text
        .splitn(2, '.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(INVALID_PRICE);
    }
    let value = text.parse::<f64>().map_err(|_| INVALID_PRICE)?;
    if value == 0.0 && text.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
        return Err(INVALID_PRICE);
    }
    Ok(value)
}

fn global_rates(
    settings: cursor_server::Result<TokenPricingSettings>,
) -> Result<Option<TokenPricingSettings>, &'static str> {
    match settings {
        Ok(rates) => Ok(rates.valid().then_some(rates)),
        Err(cursor_server::Error::Json(_)) => Ok(None),
        Err(_) => Err(UNAVAILABLE),
    }
}

impl ModelPricing {
    fn new(mode: &str, rates: Option<TokenPricingSettings>) -> Self {
        let mut result = Self {
            mode: mode.into(),
            ..Default::default()
        };
        if let Some(rates) = rates {
            result.input_per_million = rates.input_per_million.to_string();
            result.output_per_million = rates.output_per_million.to_string();
            result.cache_read_per_million = rates.cache_read_per_million.to_string();
            result.cache_write_per_million = rates.cache_write_per_million.to_string();
        }
        result
    }

    pub(crate) fn from_global(
        settings: cursor_server::Result<TokenPricingSettings>,
    ) -> Result<Self, String> {
        let rates = global_rates(settings)?;
        let mode = if rates.is_some() { "custom" } else { "unknown" };
        Ok(Self::new(mode, rates))
    }

    fn rates(&self) -> Result<TokenPricingSettings, &'static str> {
        let rates = TokenPricingSettings {
            input_per_million: price(&self.input_per_million)?,
            output_per_million: price(&self.output_per_million)?,
            cache_read_per_million: price(&self.cache_read_per_million)?,
            cache_write_per_million: price(&self.cache_write_per_million)?,
        };
        rates.valid().then_some(rates).ok_or(INVALID_PRICE)
    }
}

impl ModelPricingSnapshot {
    pub(crate) fn from_settings(
        model: StoredPricing,
        global: cursor_server::Result<TokenPricingSettings>,
    ) -> Result<Self, String> {
        let model_override = match model {
            StoredPricing::Inherit => None,
            StoredPricing::Unknown => Some(ModelPricing::new("unknown", None)),
            StoredPricing::Custom(rates) => Some(ModelPricing::new("custom", Some(rates))),
        };
        Ok(Self {
            model_override,
            inherited: ModelPricing::new("inherit", global_rates(global)?),
        })
    }
}

impl Runtime {
    pub async fn global_pricing(&self) -> Result<ModelPricing, String> {
        ModelPricing::from_global(self.gateway().await?.control().pricing_settings().await)
    }

    pub async fn set_global_pricing(&self, pricing: ModelPricing) -> Result<(), String> {
        if pricing.mode != "custom" {
            return Err("invalid global pricing mode".into());
        }
        let rates = pricing.rates()?;
        let gateway = self.gateway().await?;
        let control = gateway.control();
        global_rates(control.pricing_settings().await)?;
        control
            .set_pricing_settings(rates)
            .await
            .map(|_| ())
            .map_err(|_| "global pricing save failed".into())
    }

    pub async fn model_pricing(&self, id: &str) -> Result<ModelPricingSnapshot, String> {
        let gateway = self.gateway().await?;
        let control = gateway.control();
        let model = control.model_pricing(id).await.map_err(|_| UNAVAILABLE)?;
        ModelPricingSnapshot::from_settings(model, control.pricing_settings().await)
    }

    pub async fn set_model_pricing(&self, id: &str, pricing: ModelPricing) -> Result<(), String> {
        let setting = match pricing.mode.as_str() {
            "inherit" => StoredPricing::Inherit,
            "unknown" => StoredPricing::Unknown,
            "custom" => StoredPricing::Custom(pricing.rates()?),
            _ => return Err("invalid model pricing mode".into()),
        };
        self.gateway()
            .await?
            .control()
            .set_model_pricing(id, setting)
            .await
            .map_err(|_| "model pricing save failed".into())
    }
}
