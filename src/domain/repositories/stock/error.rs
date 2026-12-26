use thiserror::Error;

/// Failures a stock repository reports so callers can decide how to react.
///
/// Rate limiting and retries are the caller's responsibility; the repository only reports them.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StockFetchError {
    #[error("HTTP 429: rate limited")]
    RateLimited,
    /// The requested range starts before the contracted data coverage.
    #[error("requested range is outside the contracted data coverage: {message}")]
    OutOfCoverage { message: String },
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
}
