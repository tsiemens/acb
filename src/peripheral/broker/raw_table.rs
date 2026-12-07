use time::Date;

/// A single unfiltered row from a broker export, with its cells kept as they
/// appear in the source file.
///
/// The extra fields are parsed out of the cells (where present) so that
/// rows can be filtered the same way as converted transactions.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    pub cells: Vec<String>,
    /// Formatted as `Account::account_str` ("{account type} {account number}").
    pub account: Option<String>,
    pub security: Option<String>,
    /// Settlement date, or the trade date if there is no settlement date.
    pub date: Option<Date>,
}

/// The main transaction table of a broker export, including rows of every
/// type (dividends, interest, deposits, etc.), not only the ones that are
/// converted into ACB transactions.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawTable {
    pub header: Vec<String>,
    pub rows: Vec<RawRow>,
}

/// Joins an account type and number like `Account::account_str`,
/// or returns None if both are empty.
pub(crate) fn raw_account_str(
    account_type: &str,
    account_num: &str,
) -> Option<String> {
    if account_type.is_empty() && account_num.is_empty() {
        None
    } else {
        Some(format!("{account_type} {account_num}").trim().to_string())
    }
}

pub(crate) fn non_empty(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}
