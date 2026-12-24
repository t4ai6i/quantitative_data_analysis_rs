use crate::domain::models::statement::model::FinancialDisclosure;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchScoringData {
    pub code: String,
    pub target_date: NaiveDate,
    pub fetched_at: DateTime<Utc>,
    pub status: FetchStatus,
    pub error_type: Option<FetchErrorType>,
    pub history_error: Option<String>,
    pub company: Option<FetchCompany>,
    pub price: Option<FetchPrice>,
    /// Window of daily bars scanned for `price_adjustments`; `None` when it could not be verified.
    #[serde(default)]
    pub price_range: Option<FetchPriceRange>,
    /// Ex-rights days (`AdjFactor != 1`) found in `price_range`, i.e. splits and reverse splits.
    #[serde(default)]
    pub price_adjustments: Vec<FetchPriceAdjustment>,
    pub latest_statement: Option<FetchLatestStatement>,
    pub full_year_sales: Vec<FetchFullYearSales>,
    pub financial_disclosures: Vec<FinancialDisclosure>,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchStatus {
    Ok,
    RateLimited,
    EmptyData,
    IncompleteHistory,
    Failed,
    Skipped,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchErrorType {
    RateLimited,
    EmptyCompany,
    EmptyStock,
    EmptyStatement,
    IncompleteHistory,
    InvalidCode,
    RepositoryError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FetchCompany {
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FetchPrice {
    pub date: Option<NaiveDate>,
    pub close: Option<f64>,
    pub adj_close: Option<f64>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchPriceRange {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Copy, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchPriceAdjustment {
    pub date: NaiveDate,
    pub adj_factor: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FetchLatestStatement {
    pub disclosed_date: Option<NaiveDate>,
    pub eps: Option<f64>,
    pub bps: Option<f64>,
    pub annual_dividend_forecast: Option<f64>,
    pub profit: Option<f64>,
    pub equity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FetchFullYearSales {
    pub current_fiscal_year_end_date: Option<NaiveDate>,
    pub disclosed_date: Option<NaiveDate>,
    pub net_sales: Option<f64>,
}
