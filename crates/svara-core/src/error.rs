use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("database error: {0}")]
    Database(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("transaction error: {0}")]
    Transaction(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("metadata error: {0}")]
    Metadata(String),
    #[error("import error: {0}")]
    Import(String),
    #[error("SQLite parse error: {0}")]
    Sqlite(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("CSV error: {0}")]
    Csv(#[from] csv::Error),
    #[error("HTTP error: {0}")]
    Http(String),
}

impl From<redb::DatabaseError> for CoreError {
    fn from(e: redb::DatabaseError) -> Self { Self::Database(e.to_string()) }
}
impl From<redb::StorageError> for CoreError {
    fn from(e: redb::StorageError) -> Self { Self::Storage(e.to_string()) }
}
impl From<redb::TransactionError> for CoreError {
    fn from(e: redb::TransactionError) -> Self { Self::Transaction(e.to_string()) }
}
impl From<redb::TableError> for CoreError {
    fn from(e: redb::TableError) -> Self { Self::Database(e.to_string()) }
}
impl From<redb::CommitError> for CoreError {
    fn from(e: redb::CommitError) -> Self { Self::Transaction(e.to_string()) }
}
impl From<lofty::error::FileParseError> for CoreError {
    fn from(e: lofty::error::FileParseError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::error::FileEncodingError> for CoreError {
    fn from(e: lofty::error::FileEncodingError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::error::TagEncodingError> for CoreError {
    fn from(e: lofty::error::TagEncodingError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::error::TagParseError> for CoreError {
    fn from(e: lofty::error::TagParseError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::error::UnknownFormatError> for CoreError {
    fn from(e: lofty::error::UnknownFormatError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::id3::v2::error::FrameEncodingError> for CoreError {
    fn from(e: lofty::id3::v2::error::FrameEncodingError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::id3::v2::error::FrameParseError> for CoreError {
    fn from(e: lofty::id3::v2::error::FrameParseError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<lofty::id3::v2::error::FrameIdParseError> for CoreError {
    fn from(e: lofty::id3::v2::error::FrameIdParseError) -> Self { Self::Metadata(e.to_string()) }
}
impl From<reqwest::Error> for CoreError {
    fn from(e: reqwest::Error) -> Self { Self::Http(e.to_string()) }
}

pub type CoreResult<T> = Result<T, CoreError>;
