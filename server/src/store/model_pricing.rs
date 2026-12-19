use super::{Store, TokenPricingSettings};
use crate::{Error, Result};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModelPricing {
    Inherit,
    Unknown,
    Custom(TokenPricingSettings),
}

impl Store {
    async fn channel_model_pricing(&self, id: &str) -> Result<Option<ModelPricing>> {
        let row = sqlx::query_as(
            "SELECT price.model_hash IS NOT NULL, input_per_million, output_per_million,
                    cache_read_per_million, cache_write_per_million
             FROM channel_models LEFT JOIN model_pricing AS price USING(model_hash)
             WHERE channel_models.model_hash = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| match row {
            (false, _, _, _, _) => ModelPricing::Inherit,
            (
                true,
                Some(input_per_million),
                Some(output_per_million),
                Some(cache_read_per_million),
                Some(cache_write_per_million),
            ) => ModelPricing::Custom(TokenPricingSettings {
                input_per_million,
                output_per_million,
                cache_read_per_million,
                cache_write_per_million,
            }),
            _ => ModelPricing::Unknown,
        }))
    }

    pub(crate) async fn model_pricing(&self, id: &str) -> Result<ModelPricing> {
        self.channel_model_pricing(id)
            .await?
            .ok_or_else(|| Error::Config("unknown channel model".into()))
    }

    pub(crate) async fn set_model_pricing(&self, id: &str, pricing: ModelPricing) -> Result<()> {
        let _write = self.writes.lock().await;
        if self.model_pricing(id).await? == pricing {
            return Ok(());
        }
        let rates = match pricing {
            ModelPricing::Inherit => {
                sqlx::query("DELETE FROM model_pricing WHERE model_hash = ?")
                    .bind(id)
                    .execute(&self.pool)
                    .await?;
                return Ok(());
            }
            ModelPricing::Unknown => None,
            ModelPricing::Custom(rates) if rates.valid() => Some(rates),
            ModelPricing::Custom(_) => return Err(Error::Config("invalid token price".into())),
        };
        sqlx::query(
            "INSERT INTO model_pricing(model_hash, input_per_million, output_per_million,
                                       cache_read_per_million, cache_write_per_million)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(model_hash) DO UPDATE SET
                input_per_million = excluded.input_per_million,
                output_per_million = excluded.output_per_million,
                cache_read_per_million = excluded.cache_read_per_million,
                cache_write_per_million = excluded.cache_write_per_million",
        )
        .bind(id)
        .bind(rates.map(|rates| rates.input_per_million))
        .bind(rates.map(|rates| rates.output_per_million))
        .bind(rates.map(|rates| rates.cache_read_per_million))
        .bind(rates.map(|rates| rates.cache_write_per_million))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(super) async fn call_pricing(&self, id: &str) -> Result<Option<TokenPricingSettings>> {
        let rates = match self.channel_model_pricing(id).await? {
            Some(ModelPricing::Unknown) => return Ok(None),
            Some(ModelPricing::Custom(rates)) => rates,
            Some(ModelPricing::Inherit) | None => match self.pricing_settings().await {
                Ok(rates) => rates,
                Err(Error::Json(_)) => return Ok(None),
                Err(error) => return Err(error),
            },
        };
        Ok(rates.valid().then_some(rates))
    }
}
