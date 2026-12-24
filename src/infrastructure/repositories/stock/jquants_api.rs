use crate::domain::models::stock::model;
use crate::domain::repositories::stock::error::StockFetchError;
use crate::domain::repositories::stock::queries::get_stocks_by_date::Query;
use crate::domain::repositories::stock::{queries, repository};
use crate::infrastructure::jquants_api::JQuantsAPI;
use crate::infrastructure::repositories::statement::jquants_api::collect_pages;
use crate::infrastructure::repositories::stock::structures::jquants_api::Response;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::NaiveDate;
use query_string_builder::QueryString;
use rayon::prelude::*;
use reqwest::Client;
use serde_json::Value;

const EQUITIES_BARS_DAILY_URL: &str = "https://api.jquants.com/v2/equities/bars/daily";

fn to_row_stocks(values: &[Value]) -> Vec<model::RowStock> {
    values
        .par_iter()
        .map(|value| From::from(Response(value)))
        .collect()
}

// J-Quants reports a range before the plan's coverage as HTTP 400 with this message.
fn classify_http_error(status: u16, message: String) -> StockFetchError {
    match status {
        429 => StockFetchError::RateLimited,
        400 if message.contains("subscription covers") => {
            StockFetchError::OutOfCoverage { message }
        }
        status => StockFetchError::Http { status, message },
    }
}

async fn get_json(client: &Client, api_key: &str, url: String) -> Result<Value> {
    let response = client.get(url).header("x-api-key", api_key).send().await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response.json().await?);
    }
    let message = response.text().await.unwrap_or_default();
    Err(classify_http_error(status.as_u16(), message).into())
}

fn build_daily_bars_query(
    code: Option<&str>,
    date: Option<NaiveDate>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    pagination_key: Option<&str>,
) -> String {
    let mut qs = QueryString::new();
    if let Some(code) = code {
        qs = qs.with("code", code);
    }
    let date = date.map(|date| date.to_string());
    if let Some(date) = date.as_deref() {
        qs = qs.with("date", date);
    }
    let from = from.map(|from| from.to_string());
    if let Some(from) = from.as_deref() {
        qs = qs.with("from", from);
    }
    let to = to.map(|to| to.to_string());
    if let Some(to) = to.as_deref() {
        qs = qs.with("to", to);
    }
    if let Some(pagination_key) = pagination_key {
        qs = qs.with("pagination_key", pagination_key);
    }
    qs.to_string()
}

#[async_trait]
impl repository::Stock for JQuantsAPI {
    async fn get_base_date_prices(&self, query: &Query) -> Result<model::BaseDatePrices> {
        self.fetch_base_date_prices(query.date).await
    }

    async fn get_row_stock<'a>(
        &self,
        query: &queries::get_stock::Query<'a>,
    ) -> Result<model::RowStock> {
        let code = query.code.unwrap_or("");
        let rows = self
            .fetch_daily_bars(
                Some(code),
                None,
                Some(query.target_date),
                Some(query.target_date),
                None,
            )
            .await?;
        rows.into_iter()
            .next()
            .with_context(|| format!("Not found stock. code = {code}"))
    }

    async fn get_vec_row_stock<'a>(
        &self,
        query: &queries::get_stocks::Query<'a>,
    ) -> Result<Vec<model::RowStock>> {
        self.fetch_daily_bars(
            Some(query.code.unwrap_or("")),
            None,
            Some(query.start_date.unwrap_or_default()),
            Some(query.end_date.unwrap_or_default()),
            None,
        )
        .await
    }

    async fn get_vec_row_stock_by_date(&self, query: &Query) -> Result<Vec<model::RowStock>> {
        self.fetch_daily_bars(None, Some(query.date), None, None, None)
            .await
    }
}

impl JQuantsAPI {
    async fn fetch_base_date_prices(
        &self,
        effective_date: NaiveDate,
    ) -> Result<model::BaseDatePrices> {
        let mut rows = Vec::new();
        let mut pagination_key: Option<String> = None;

        loop {
            let qs = build_daily_bars_query(
                None,
                Some(effective_date),
                None,
                None,
                pagination_key.as_deref(),
            );
            let daily_quotes_url = format!("{EQUITIES_BARS_DAILY_URL}{qs}");
            let response = Client::new()
                .get(daily_quotes_url)
                .header("x-api-key", self.api_key.to_string())
                .send()
                .await?;
            let response = response.json::<serde_json::Value>().await?;
            let Some(page_rows) = response["data"].as_array() else {
                bail!(
                    "response[data] in response not found. effective_date = {}",
                    effective_date
                );
            };
            let page_rows = page_rows
                .iter()
                .map(|row| model::BaseDatePrice::try_from(Response(row)))
                .collect::<Result<Vec<_>>>()?;
            rows.extend(page_rows);
            pagination_key = response["pagination_key"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned);
            if pagination_key.is_none() {
                break;
            }
        }
        Ok(model::BaseDatePrices(rows))
    }

    async fn fetch_daily_bars(
        &self,
        code: Option<&str>,
        date: Option<NaiveDate>,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        target_date: Option<NaiveDate>,
    ) -> Result<Vec<model::RowStock>> {
        let client = Client::new();
        let pages = collect_pages(|pagination_key| {
            let client = &client;
            async move {
                let qs = build_daily_bars_query(code, date, from, to, pagination_key.as_deref());
                get_json(
                    client,
                    &self.api_key,
                    format!("{EQUITIES_BARS_DAILY_URL}{qs}"),
                )
                .await
            }
        })
        .await
        .with_context(|| {
            format!(
                "failed to fetch daily bars. code = {}, target_date = {}, from = {:?}, to = {:?}",
                code.unwrap_or(""),
                target_date
                    .or(date)
                    .map(|date| date.to_string())
                    .unwrap_or_default(),
                from,
                to
            )
        })?;
        Ok(to_row_stocks(&pages))
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::models::stock::model;
    use crate::domain::repositories::stock::queries;
    use crate::domain::repositories::stock::repository::Stock;
    use crate::infrastructure::jquants_api::JQuantsAPI;
    use crate::shared::jquants_api::setup::Setup;
    use chrono::NaiveDate;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::{classify_http_error, collect_pages, to_row_stocks};
    use crate::domain::repositories::stock::error::StockFetchError;

    #[tokio::test]
    async fn rows_from_every_page_keep_their_adjustment_factor() {
        let pages = collect_pages(|key| async move {
            Ok(match key.as_deref() {
                None => json!({
                    "data": [{"Date": "2026-11-26", "AdjFactor": 1.0}],
                    "pagination_key": "next"
                }),
                Some("next") => json!({"data": [{"Date": "2026-11-27", "AdjFactor": 0.3333}]}),
                Some(other) => panic!("unexpected key {other}"),
            })
        })
        .await
        .unwrap();
        let rows = to_row_stocks(&pages);
        assert_eq!(
            rows.iter().map(|row| row.adj_factor).collect::<Vec<_>>(),
            [Some(1.0), Some(0.3333)]
        );
    }

    #[test]
    fn http_errors_are_reported_without_being_mistaken_for_empty_data() {
        let coverage = "Your subscription covers the following dates: 2021-12-23 ~ .";
        assert_eq!(
            classify_http_error(429, String::new()),
            StockFetchError::RateLimited
        );
        assert_eq!(
            classify_http_error(400, coverage.into()),
            StockFetchError::OutOfCoverage {
                message: coverage.into()
            }
        );
        for (status, message) in [(400, "bad request"), (500, "Unexpected error.")] {
            assert_eq!(
                classify_http_error(status, message.into()),
                StockFetchError::Http {
                    status,
                    message: message.into()
                }
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires JQUANTS_API_KEY and live J-Quants API"]
    async fn get_row_stock_test() -> anyhow::Result<()> {
        let token = Setup::run()?;
        let repository = JQuantsAPI::new(token)?;
        let query = queries::get_stock::Query {
            code: Some("84730"),
            market: None,
            target_date: NaiveDate::from_ymd_opt(2025, 8, 27).unwrap(),
        };
        let actual = repository.get_row_stock(&query).await?;
        let expected = model::RowStock {
            date: NaiveDate::from_ymd_opt(2025, 8, 27),
            open: Some(6923.0),
            high: Some(6925.0),
            low: Some(6746.0),
            close: Some(6752.0),
            adj_close: Some(3376.0),
            volume: Some(3731200),
            adj_open: Some(3461.5),
            adj_high: Some(3462.5),
            adj_low: Some(3373.0),
            adj_volume: Some(7462400.0),
            adj_factor: Some(1.0),
        };
        assert_eq!(actual, expected);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires JQUANTS_API_KEY and live J-Quants API"]
    async fn get_vec_row_stock_test() -> anyhow::Result<()> {
        let token = Setup::run()?;
        let repository = JQuantsAPI::new(token)?;
        let query = queries::get_stocks::Query {
            code: Some("84730"),
            market: None,
            start_date: Some(NaiveDate::from_ymd_opt(2023, 1, 1).unwrap()),
            end_date: Some(NaiveDate::from_ymd_opt(2023, 12, 31).unwrap()),
        };
        let vec_row_stock = repository.get_vec_row_stock(&query).await?;
        assert_eq!(vec_row_stock.len(), 246);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires JQUANTS_API_KEY and live J-Quants API"]
    async fn get_base_date_prices_test() -> anyhow::Result<()> {
        let token = Setup::run()?;
        let repository = JQuantsAPI::new(token)?;
        let query = queries::get_stocks_by_date::Query {
            date: NaiveDate::from_ymd_opt(2026, 8, 28).unwrap(),
        };

        let actual = repository.get_base_date_prices(&query).await?;

        assert!(!actual.is_empty());
        assert!(actual.iter().any(|row| !row.code.is_empty()));
        assert!(actual.iter().any(|row| row.adj_close.is_some()));

        Ok(())
    }
}
