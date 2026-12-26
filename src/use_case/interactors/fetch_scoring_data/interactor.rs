use anyhow::Result;
use async_trait::async_trait;
use chrono::Months;

use crate::domain::models::company::model as company_model;
use crate::domain::models::statement::model as statement_model;
use crate::domain::models::stock::model as stock_model;
use crate::domain::repositories;
use crate::domain::repositories::company::queries::get_company;
use crate::domain::repositories::statement::queries::get_statements;
use crate::domain::repositories::stock::error::StockFetchError;
use crate::domain::repositories::stock::queries::{get_stock, get_stocks};
use crate::presenter::presenters::fetch_scoring_data::output;
use crate::use_case::interfaces::fetch_scoring_data::{input, use_case};

/// How far before the target date daily bars are scanned for splits and reverse splits.
const PRICE_LOOKBACK_MONTHS: u32 = 24;

struct PriceWindow {
    row: stock_model::RowStock,
    range: Option<output::FetchPriceRange>,
    adjustments: Vec<output::FetchPriceAdjustment>,
}

type FetchFailure = (output::FetchStatus, output::FetchErrorType);

#[derive(Debug, Copy, Clone, Ord, PartialOrd, Eq, PartialEq)]
pub struct FetchScoringData<'a, CR, SR, SMR> {
    company_repository: &'a CR,
    stock_repository: &'a SR,
    statement_repository: &'a SMR,
}

impl<'a, CR, SR, SMR> FetchScoringData<'a, CR, SR, SMR> {
    pub fn new(
        company_repository: &'a CR,
        stock_repository: &'a SR,
        statement_repository: &'a SMR,
    ) -> Self {
        Self {
            company_repository,
            stock_repository,
            statement_repository,
        }
    }
}

impl<CR, SR, SMR> FetchScoringData<'_, CR, SR, SMR>
where
    SR: repositories::stock::repository::Stock + Send + Sync,
{
    /// Fetches the target-date price and the splits in the preceding window with one range request.
    ///
    /// A range before the contracted coverage falls back to the single-day price; the split
    /// history is then unverifiable (`range: None`) rather than assumed to be empty.
    async fn fetch_price(
        &self,
        input: &input::FetchScoringData,
    ) -> Result<PriceWindow, FetchFailure> {
        let code = Some(input.code.as_str());
        let from = input
            .target_date
            .checked_sub_months(Months::new(PRICE_LOOKBACK_MONTHS))
            .unwrap_or(input.target_date);
        let query = get_stocks::Query {
            code,
            market: None,
            start_date: Some(from),
            end_date: Some(input.target_date),
        };
        match self.stock_repository.get_vec_row_stock(&query).await {
            Ok(rows) => {
                let row = rows
                    .iter()
                    .find(|row| row.date == Some(input.target_date))
                    .copied()
                    .ok_or((
                        output::FetchStatus::EmptyData,
                        output::FetchErrorType::EmptyStock,
                    ))?;
                let range = rows
                    .iter()
                    .all(|row| row.adj_factor.is_some_and(f64::is_finite))
                    .then_some(output::FetchPriceRange {
                        from,
                        to: input.target_date,
                    });
                let mut adjustments = rows
                    .iter()
                    .filter_map(|row| {
                        Some(output::FetchPriceAdjustment {
                            date: row.date?,
                            adj_factor: row.adj_factor?,
                        })
                    })
                    .filter(|adjustment| range.is_some() && adjustment.adj_factor != 1.0)
                    .collect::<Vec<_>>();
                adjustments.sort_by_key(|adjustment| adjustment.date);
                Ok(PriceWindow {
                    row,
                    range,
                    adjustments,
                })
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<StockFetchError>(),
                    Some(StockFetchError::OutOfCoverage { .. })
                ) =>
            {
                let query = get_stock::Query {
                    code,
                    market: None,
                    target_date: input.target_date,
                };
                self.stock_repository
                    .get_row_stock(&query)
                    .await
                    .map(|row| PriceWindow {
                        row,
                        range: None,
                        adjustments: vec![],
                    })
                    .map_err(|error| fetch_failure(&error))
            }
            Err(error) => Err(fetch_failure(&error)),
        }
    }
}

fn fetch_failure(error: &anyhow::Error) -> FetchFailure {
    match error.downcast_ref::<StockFetchError>() {
        Some(StockFetchError::RateLimited) => (
            output::FetchStatus::RateLimited,
            output::FetchErrorType::RateLimited,
        ),
        Some(StockFetchError::Http { .. }) => (
            output::FetchStatus::Failed,
            output::FetchErrorType::RepositoryError,
        ),
        _ => (
            output::FetchStatus::EmptyData,
            output::FetchErrorType::EmptyStock,
        ),
    }
}

#[async_trait]
impl<CR, SR, SMR> use_case::FetchScoringData for FetchScoringData<'_, CR, SR, SMR>
where
    CR: repositories::company::repository::Company + Send + Sync,
    SR: repositories::stock::repository::Stock + Send + Sync,
    SMR: repositories::statement::repository::Statement + Send + Sync,
{
    async fn handle(&self, input: input::FetchScoringData) -> Result<output::FetchScoringData> {
        let query = get_company::Query {
            code: input.code.as_str(),
            market: None,
        };
        let row_company = self.company_repository.get_row_company(&query).await;
        let Ok(row_company) = row_company else {
            return Ok(output::FetchScoringData {
                code: input.code,
                target_date: input.target_date,
                fetched_at: input.fetched_at,
                status: output::FetchStatus::EmptyData,
                error_type: Some(output::FetchErrorType::EmptyCompany),
                history_error: None,
                company: None,
                price: None,
                price_range: None,
                price_adjustments: vec![],
                latest_statement: None,
                full_year_sales: vec![],
                financial_disclosures: vec![],
            });
        };

        let PriceWindow {
            row: row_stock,
            range: price_range,
            adjustments: price_adjustments,
        } = match self.fetch_price(&input).await {
            Ok(window) => window,
            Err((status, error_type)) => {
                return Ok(output::FetchScoringData {
                    code: input.code,
                    target_date: input.target_date,
                    fetched_at: input.fetched_at,
                    status,
                    error_type: Some(error_type),
                    history_error: None,
                    company: Some(output::FetchCompany::from(row_company)),
                    price: None,
                    price_range: None,
                    price_adjustments: vec![],
                    latest_statement: None,
                    full_year_sales: vec![],
                    financial_disclosures: vec![],
                });
            }
        };

        let query = get_statements::Query {
            code: Some(input.code.as_str()),
        };
        let mut row_statements = match self.statement_repository.get_row_statements(&query).await {
            Ok(statements) => statements,
            Err(error) => {
                return Ok(output::FetchScoringData {
                    code: input.code,
                    target_date: input.target_date,
                    fetched_at: input.fetched_at,
                    status: output::FetchStatus::IncompleteHistory,
                    error_type: Some(output::FetchErrorType::IncompleteHistory),
                    history_error: Some(error.to_string()),
                    company: Some(output::FetchCompany::from(row_company)),
                    price: Some(output::FetchPrice::from(row_stock)),
                    price_range,
                    price_adjustments,
                    latest_statement: None,
                    full_year_sales: vec![],
                    financial_disclosures: vec![],
                });
            }
        };

        if row_statements.is_empty() {
            return Ok(output::FetchScoringData {
                code: input.code,
                target_date: input.target_date,
                fetched_at: input.fetched_at,
                status: output::FetchStatus::EmptyData,
                error_type: Some(output::FetchErrorType::EmptyStatement),
                history_error: None,
                company: Some(output::FetchCompany::from(row_company)),
                price: Some(output::FetchPrice::from(row_stock)),
                price_range,
                price_adjustments,
                latest_statement: None,
                full_year_sales: vec![],
                financial_disclosures: vec![],
            });
        }
        if row_statements.iter().any(|row| row.disclosure.is_none()) {
            return Ok(output::FetchScoringData {
                code: input.code,
                target_date: input.target_date,
                fetched_at: input.fetched_at,
                status: output::FetchStatus::IncompleteHistory,
                error_type: Some(output::FetchErrorType::IncompleteHistory),
                history_error: Some(
                    "financial disclosure history is incomplete; regenerate the statement data"
                        .to_string(),
                ),
                company: Some(output::FetchCompany::from(row_company)),
                price: Some(output::FetchPrice::from(row_stock)),
                price_range,
                price_adjustments,
                latest_statement: None,
                full_year_sales: vec![],
                financial_disclosures: row_statements
                    .into_iter()
                    .filter_map(|row| row.disclosure)
                    .collect(),
            });
        }

        row_statements.sort_by_key(|row| {
            (
                row.disclosed_date,
                row.disclosure
                    .as_ref()
                    .map(|disclosure| disclosure.disclosed_time),
            )
        });
        let financial_disclosures = row_statements
            .iter()
            .filter_map(|row| row.disclosure.clone())
            .collect();
        let full_year_statements = row_statements
            .into_iter()
            .filter(statement_model::RowStatement::is_usable_full_year)
            .collect::<Vec<_>>();
        let latest_statement = full_year_statements.last().cloned();
        let full_year_sales = full_year_statements
            .into_iter()
            .map(output::FetchFullYearSales::from)
            .collect::<Vec<_>>();

        Ok(output::FetchScoringData {
            code: input.code,
            target_date: input.target_date,
            fetched_at: input.fetched_at,
            status: output::FetchStatus::Ok,
            error_type: None,
            history_error: None,
            company: Some(output::FetchCompany::from(row_company)),
            price: Some(output::FetchPrice::from(row_stock)),
            price_range,
            price_adjustments,
            latest_statement: latest_statement.map(output::FetchLatestStatement::from),
            full_year_sales,
            financial_disclosures,
        })
    }
}

impl From<company_model::RowCompany> for output::FetchCompany {
    fn from(value: company_model::RowCompany) -> Self {
        Self { name: value.name }
    }
}

impl From<stock_model::RowStock> for output::FetchPrice {
    fn from(value: stock_model::RowStock) -> Self {
        Self {
            date: value.date,
            close: value.close,
            adj_close: value.adj_close,
        }
    }
}

impl From<statement_model::RowStatement> for output::FetchLatestStatement {
    fn from(value: statement_model::RowStatement) -> Self {
        Self {
            disclosed_date: value.disclosed_date,
            eps: value.eps,
            bps: value.bps,
            annual_dividend_forecast: value.annual_dividend_forecast,
            profit: value.profit,
            equity: value.equity,
        }
    }
}

impl From<statement_model::RowStatement> for output::FetchFullYearSales {
    fn from(value: statement_model::RowStatement) -> Self {
        Self {
            current_fiscal_year_end_date: value.current_fiscal_year_end_date,
            disclosed_date: value.disclosed_date,
            net_sales: value.net_sales,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::repositories::statement::structures::jquants_api::Response;
    use chrono::{NaiveDate, Utc};
    use serde_json::json;

    struct Company;
    struct Stock {
        rows: Vec<stock_model::RowStock>,
        error: Option<StockFetchError>,
        range_queries: std::sync::Mutex<Vec<(Option<NaiveDate>, Option<NaiveDate>)>>,
        single_day_calls: std::sync::atomic::AtomicUsize,
    }

    impl Stock {
        fn new(rows: Vec<stock_model::RowStock>) -> Self {
            Self {
                rows,
                error: None,
                range_queries: Default::default(),
                single_day_calls: Default::default(),
            }
        }

        fn failing(error: StockFetchError, fallback_row: stock_model::RowStock) -> Self {
            Self {
                error: Some(error),
                ..Self::new(vec![fallback_row])
            }
        }
    }

    fn bar(date: &str, adj_factor: Option<f64>) -> stock_model::RowStock {
        stock_model::RowStock {
            date: date.parse().ok(),
            close: Some(100.0),
            adj_close: Some(50.0),
            adj_factor,
            ..Default::default()
        }
    }

    fn ok_stock() -> Stock {
        Stock::new(vec![bar("2026-08-01", Some(1.0))])
    }

    struct Statements {
        rows: Vec<statement_model::RowStatement>,
        fail: bool,
    }

    #[async_trait]
    impl repositories::company::repository::Company for Company {
        async fn get_row_company<'a>(
            &self,
            _: &get_company::Query<'a>,
        ) -> Result<company_model::RowCompany> {
            Ok(company_model::RowCompany::default())
        }

        async fn get_vec_row_company(&self) -> Result<Vec<company_model::RowCompany>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl repositories::stock::repository::Stock for Stock {
        async fn get_row_stock<'a>(
            &self,
            _: &get_stock::Query<'a>,
        ) -> Result<stock_model::RowStock> {
            self.single_day_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.rows[0])
        }

        async fn get_vec_row_stock<'a>(
            &self,
            query: &repositories::stock::queries::get_stocks::Query<'a>,
        ) -> Result<Vec<stock_model::RowStock>> {
            self.range_queries
                .lock()
                .unwrap()
                .push((query.start_date, query.end_date));
            match &self.error {
                Some(error) => Err(error.clone().into()),
                None => Ok(self.rows.clone()),
            }
        }

        async fn get_vec_row_stock_by_date(
            &self,
            _: &repositories::stock::queries::get_stocks_by_date::Query,
        ) -> Result<Vec<stock_model::RowStock>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl repositories::statement::repository::Statement for Statements {
        async fn get_row_statements<'a>(
            &self,
            _: &get_statements::Query<'a>,
        ) -> Result<Vec<statement_model::RowStatement>> {
            if self.fail {
                anyhow::bail!("page fetch failed");
            }
            Ok(self.rows.clone())
        }
    }

    fn row(
        date: &str,
        time: &str,
        number: &str,
        period: &str,
        sales: &str,
    ) -> statement_model::RowStatement {
        let value = json!({
            "Code": "12340", "DiscDate": date, "DiscTime": time, "DiscNo": number,
            "DocType": "FinancialStatements_Consolidated_JP", "CurPerType": period,
            "CurFYEn": "2026-03-31", "Sales": sales, "OP": "90", "FOP": ""
        });
        statement_model::RowStatement::try_from(Response {
            code: "1234".into(),
            value: &value,
        })
        .unwrap()
    }

    fn input() -> input::FetchScoringData {
        input::FetchScoringData::new(
            "1234".into(),
            NaiveDate::from_ymd_opt(2026, 8, 1).unwrap(),
            Utc::now(),
        )
    }

    #[tokio::test]
    async fn history_is_sorted_but_annual_projections_exclude_quarters() {
        use crate::use_case::interfaces::fetch_scoring_data::use_case::FetchScoringData as _;
        let statements = Statements {
            rows: vec![
                row("2026-08-01", "15:00:00", "1", "1Q", "25"),
                row("2026-05-01", "15:00:00", "2", "FY", "100"),
                row("2026-08-01", "09:00:00", "9", "1Q", "20"),
            ],
            fail: false,
        };
        let result = FetchScoringData::new(&Company, &ok_stock(), &statements)
            .handle(input())
            .await
            .unwrap();
        assert_eq!(
            result
                .financial_disclosures
                .iter()
                .map(|d| d.disclosure_number.as_str())
                .collect::<Vec<_>>(),
            ["2", "9", "1"]
        );
        assert_eq!(result.full_year_sales.len(), 1);
        assert_eq!(result.full_year_sales[0].net_sales, Some(100.0));
        assert_eq!(
            result.latest_statement.unwrap().disclosed_date,
            NaiveDate::from_ymd_opt(2026, 5, 1)
        );
        let json = serde_json::to_value(result.financial_disclosures).unwrap();
        assert_eq!(
            json[2]["forecast_operating_profit"],
            serde_json::Value::Null
        );
    }

    #[tokio::test]
    async fn repository_failures_and_missing_history_are_marked_incomplete() {
        use crate::use_case::interfaces::fetch_scoring_data::use_case::FetchScoringData as _;
        let failing = Statements {
            rows: vec![],
            fail: true,
        };
        let failed = FetchScoringData::new(&Company, &ok_stock(), &failing)
            .handle(input())
            .await
            .unwrap();
        assert_eq!(failed.status, output::FetchStatus::IncompleteHistory);
        assert_eq!(
            failed.error_type,
            Some(output::FetchErrorType::IncompleteHistory)
        );
        assert_eq!(failed.history_error.as_deref(), Some("page fetch failed"));
        let missing = Statements {
            rows: vec![statement_model::RowStatement::default()],
            fail: false,
        };
        let missing = FetchScoringData::new(&Company, &ok_stock(), &missing)
            .handle(input())
            .await
            .unwrap();
        assert_eq!(missing.status, output::FetchStatus::IncompleteHistory);
    }

    async fn fetch_with(stock: &Stock) -> output::FetchScoringData {
        use crate::use_case::interfaces::fetch_scoring_data::use_case::FetchScoringData as _;
        let statements = Statements {
            rows: vec![row("2026-05-01", "15:00:00", "2", "FY", "100")],
            fail: false,
        };
        FetchScoringData::new(&Company, stock, &statements)
            .handle(input())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn one_range_request_yields_price_and_split_dates() {
        let stock = Stock::new(vec![
            bar("2026-07-01", Some(1.0)),
            bar("2026-07-02", Some(0.5)),
            bar("2026-07-03", Some(1.0)),
            bar("2026-08-01", Some(1.0)),
        ]);
        let result = fetch_with(&stock).await;
        assert_eq!(result.status, output::FetchStatus::Ok);
        assert_eq!(
            result.price.unwrap().date,
            NaiveDate::from_ymd_opt(2026, 8, 1)
        );
        assert_eq!(
            result.price_range,
            Some(output::FetchPriceRange {
                from: NaiveDate::from_ymd_opt(2024, 8, 1).unwrap(),
                to: NaiveDate::from_ymd_opt(2026, 8, 1).unwrap(),
            })
        );
        assert_eq!(
            result.price_adjustments,
            [output::FetchPriceAdjustment {
                date: NaiveDate::from_ymd_opt(2026, 7, 2).unwrap(),
                adj_factor: 0.5,
            }]
        );
        assert_eq!(stock.range_queries.lock().unwrap().len(), 1);
        assert_eq!(
            stock
                .single_day_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn missing_target_date_price_stays_empty_stock() {
        let result = fetch_with(&Stock::new(vec![bar("2026-07-31", Some(1.0))])).await;
        assert_eq!(result.status, output::FetchStatus::EmptyData);
        assert_eq!(result.error_type, Some(output::FetchErrorType::EmptyStock));
    }

    #[tokio::test]
    async fn rows_without_adjustment_factor_make_the_window_unverifiable() {
        let result = fetch_with(&Stock::new(vec![
            bar("2026-07-01", None),
            bar("2026-08-01", Some(1.0)),
        ]))
        .await;
        assert_eq!(result.status, output::FetchStatus::Ok);
        assert_eq!(result.price_range, None);
        assert!(result.price_adjustments.is_empty());
    }

    #[tokio::test]
    async fn out_of_coverage_falls_back_to_the_single_day_price() {
        let stock = Stock::failing(
            StockFetchError::OutOfCoverage {
                message: "Your subscription covers the following dates: 2021-12-23 ~".into(),
            },
            bar("2026-08-01", Some(1.0)),
        );
        let result = fetch_with(&stock).await;
        assert_eq!(result.status, output::FetchStatus::Ok);
        assert_eq!(result.price_range, None);
        assert_eq!(result.price.unwrap().close, Some(100.0));
        assert_eq!(
            stock
                .single_day_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn rate_limit_and_http_errors_are_not_reported_as_empty_stock() {
        for (error, status, error_type, fallback_calls) in [
            (
                StockFetchError::RateLimited,
                output::FetchStatus::RateLimited,
                output::FetchErrorType::RateLimited,
                0,
            ),
            (
                StockFetchError::Http {
                    status: 500,
                    message: "oops".into(),
                },
                output::FetchStatus::Failed,
                output::FetchErrorType::RepositoryError,
                0,
            ),
        ] {
            let stock = Stock::failing(error, bar("2026-08-01", Some(1.0)));
            let result = fetch_with(&stock).await;
            assert_eq!(result.status, status);
            assert_eq!(result.error_type, Some(error_type));
            assert_eq!(
                stock
                    .single_day_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                fallback_calls
            );
        }
    }

    #[test]
    fn json_without_price_window_fields_deserializes_as_unverifiable() {
        let mut value = serde_json::to_value(output::FetchScoringData {
            code: "1234".into(),
            target_date: NaiveDate::from_ymd_opt(2026, 8, 1).unwrap(),
            fetched_at: Utc::now(),
            status: output::FetchStatus::Ok,
            error_type: None,
            history_error: None,
            company: None,
            price: None,
            price_range: None,
            price_adjustments: vec![],
            latest_statement: None,
            full_year_sales: vec![],
            financial_disclosures: vec![],
        })
        .unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("price_range");
        object.remove("price_adjustments");
        let restored: output::FetchScoringData = serde_json::from_value(value).unwrap();
        assert_eq!(restored.price_range, None);
        assert!(restored.price_adjustments.is_empty());
    }
}
