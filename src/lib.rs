//! A reusable client for BLS labor data APIs and bulk CSV files.

mod laus_all;

pub use laus_all::{
    decode_laus_county_archive, decode_laus_state_file, LausPlace, LAUS_COUNTY_URL, LAUS_STATE_URL,
};
use reqwest::blocking::{Client as HttpClient, RequestBuilder};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

const LAUS_URL: &str = "https://api.bls.gov/publicAPI/v2/timeseries/data/";
const QCEW_URL: &str = "https://data.bls.gov/cew/data/api";
const CES_REVISIONS_URL: &str = "https://www.bls.gov/web/empsit/cesnaicsrev.htm";
const CES_REVISIONS_MIRROR_URL: &str =
    "https://worldmoneyroadmap.com/data/csv/en/us-nonfarm-payroll-revisions.csv";
const RETRY_LIMIT: usize = 3;

/// A BLS client error that can be displayed and used as an error source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Whether the source explicitly refused this request with HTTP 403.
    #[must_use]
    pub fn is_http_forbidden(&self) -> bool {
        self.0.starts_with("BLS HTTP status 403")
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

/// A decoded numeric BLS observation and its source metadata.
pub type Observation = (f64, String, String);

/// The QCEW fields needed by industry indicators.
#[derive(Clone, Debug, PartialEq)]
pub struct QcewRow {
    pub area_fips: String,
    pub own_code: String,
    pub industry_code: String,
    pub year: String,
    pub quarter: String,
    pub disclosure_code: Option<String>,
    pub qtrly_estabs: Option<f64>,
    pub month3_emplvl: Option<f64>,
    pub lq_disclosure_code: Option<String>,
    pub lq_month3_emplvl: Option<f64>,
    pub avg_wkly_wage: Option<f64>,
}

/// A QCEW area slice and the vintage/source used to retrieve it.
#[derive(Clone, Debug, PartialEq)]
pub struct QcewArea {
    pub rows: Vec<QcewRow>,
    pub vintage: String,
    pub source_url: String,
}

/// One month of the national seasonally adjusted CES total nonfarm revisions table.
#[derive(Clone, Debug, PartialEq)]
pub struct CesPayrollRevision {
    /// Reference year printed in the BLS table.
    pub year: i32,
    /// Reference month, January = 1.
    pub month: u8,
    /// First published over-the-month change, in thousands of payroll jobs.
    pub first: Option<f64>,
    /// Second published over-the-month change, in thousands of payroll jobs.
    pub second: Option<f64>,
    /// Third published over-the-month change, in thousands of payroll jobs.
    pub third: Option<f64>,
    /// Published second-minus-first revision, in thousands of payroll jobs.
    pub revision_second_minus_first: Option<f64>,
    /// Published third-minus-second revision, in thousands of payroll jobs.
    pub revision_third_minus_second: Option<f64>,
    /// Published third-minus-first revision, in thousands of payroll jobs.
    pub revision_third_minus_first: Option<f64>,
}

/// The published national CES revisions rows and official page URL.
#[derive(Clone, Debug, PartialEq)]
pub struct CesPayrollRevisions {
    /// Seasonally adjusted total nonfarm monthly changes, as published.
    pub rows: Vec<CesPayrollRevision>,
    /// Final URL returned by the BLS request.
    pub source_url: String,
}

impl QcewArea {
    /// Finds one ownership/industry row in the area slice.
    #[must_use]
    pub fn row(&self, own_code: &str, industry_code: &str) -> Option<&QcewRow> {
        self.rows
            .iter()
            .find(|row| row.own_code == own_code && row.industry_code == industry_code)
    }
}

/// The blocking BLS API client. Credentials and caching are caller-controlled.
#[derive(Clone)]
pub struct Client {
    http: HttpClient,
    api_key: Option<String>,
    cache_dir: Option<PathBuf>,
    offline: bool,
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Client")
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("cache_dir", &self.cache_dir)
            .field("offline", &self.offline)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client with an optional API key and caller-owned cache directory.
    ///
    /// Set `BLS_DATA_OFFLINE=1` to use cache entries only. No global cache path is selected.
    ///
    /// # Errors
    /// Returns an error if the HTTP client cannot be initialized.
    pub fn new(api_key: Option<String>, cache_dir: Option<PathBuf>) -> Result<Self, Error> {
        let http = HttpClient::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|error| Error(error.to_string()))?;
        Ok(Self {
            http,
            api_key: api_key.filter(|key| !key.trim().is_empty()),
            cache_dir,
            offline: std::env::var("BLS_DATA_OFFLINE").as_deref() == Ok("1"),
        })
    }

    /// Creates a client using `BLS_API_KEY` when set and no persistent cache.
    ///
    /// # Errors
    /// Returns an error if the HTTP client cannot be initialized.
    pub fn from_env() -> Result<Self, Error> {
        Self::new(std::env::var("BLS_API_KEY").ok(), None)
    }

    /// Every county's or state's latest LAUS month per measure from one
    /// download of the national file, keyed by FIPS, and the URL.
    /// Never cached: the files are revised monthly. www.bls.gov refuses a
    /// request without a contact, so `BLS_USER_AGENT` must hold yours, for
    /// example a name and an email address.
    ///
    /// # Errors
    /// Returns an error for an unsupported level, offline mode, transport,
    /// HTTP or a malformed file.
    pub fn laus_all(
        &self,
        level: &str,
    ) -> Result<(std::collections::BTreeMap<String, LausPlace>, &'static str), Error> {
        let url = match level {
            "county" => LAUS_COUNTY_URL,
            "state" => LAUS_STATE_URL,
            _ => return Err(Error(format!("no all-places LAUS file for {level}"))),
        };
        if self.offline {
            return Err(Error(
                "offline mode cannot fetch the LAUS national file".into(),
            ));
        }
        let user_agent = std::env::var("BLS_USER_AGENT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                Error("www.bls.gov refuses requests without a contact: set BLS_USER_AGENT to a name and email address".into())
            })?;
        let mut last_error = String::new();
        for attempt in 0..=RETRY_LIMIT {
            match self
                .http
                .get(url)
                .header(reqwest::header::USER_AGENT, &user_agent)
                .send()
            {
                Ok(response) if response.status().is_success() => {
                    let bytes = response.bytes().map_err(|error| Error(error.to_string()))?;
                    let places = if level == "county" {
                        decode_laus_county_archive(&bytes)?
                    } else {
                        decode_laus_state_file(&bytes)?
                    };
                    return Ok((places, url));
                }
                Ok(response) => {
                    last_error = format!("HTTP {} from {url}", response.status());
                    if !response.status().is_server_error() {
                        break;
                    }
                }
                Err(error) => last_error = error.to_string(),
            }
            if attempt < RETRY_LIMIT {
                thread::sleep(Duration::from_millis(
                    500 * (u64::try_from(attempt).unwrap_or(0) + 1),
                ));
            }
        }
        Err(Error(last_error))
    }

    /// Fetches and decodes monthly values for one batch of LAUS series identifiers.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, JSON, or top-level BLS API failures.
    pub fn laus_values(
        &self,
        series: &[String],
    ) -> Result<HashMap<String, Result<Observation, Error>>, Error> {
        if series.is_empty() {
            return Ok(HashMap::new());
        }
        let mut payload = json!({"seriesid": series});
        if let Some(key) = &self.api_key {
            payload["registrationKey"] = Value::String(key.clone());
        }
        let (bytes, _) = self.request(LAUS_URL, Some(&payload))?;
        decode_laus(&bytes)
    }

    /// Fetches the latest published observations for arbitrary BLS API series IDs.
    ///
    /// The keyless API returns its default recent window; a configured key raises
    /// the provider's request limits. The caller supplies each series' published unit.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, JSON, or top-level BLS API failures.
    pub fn series_values(
        &self,
        series: &[String],
    ) -> Result<HashMap<String, Result<Observation, Error>>, Error> {
        if series.is_empty() {
            return Ok(HashMap::new());
        }
        let mut payload = json!({"seriesid": series});
        if let Some(key) = &self.api_key {
            payload["registrationKey"] = Value::String(key.clone());
        }
        let (bytes, _) = self.request(LAUS_URL, Some(&payload))?;
        decode_series_values(&bytes)
    }

    /// Fetches the newest expected BLS QCEW area CSV and retains industry rows.
    ///
    /// QCEW publishes with an approximately two-quarter lag. The client probes
    /// that newest expected quarter and falls back to the immediately preceding
    /// quarter when BLS returns HTTP 404.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, or malformed CSV responses.
    pub fn qcew_area(&self, area_fips: &str) -> Result<QcewArea, Error> {
        let periods = qcew_period_candidates(std::time::SystemTime::now());
        let mut last_error = None;
        for (index, (year, quarter)) in periods.into_iter().enumerate() {
            let url = format!("{QCEW_URL}/{year}/{quarter}/area/{area_fips}.csv");
            match self.request(&url, None) {
                Ok((bytes, final_url)) => {
                    return decode_qcew_area(&bytes, area_fips, final_url);
                }
                Err(error) if index == 0 && is_not_found(&error) => {
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| Error("QCEW period candidates exhausted".into())))
    }

    /// Fetches the QCEW area CSV and extracts the all-covered, all-industry wage.
    ///
    /// This compatibility helper uses `own_code=0` and `industry_code=10`, the
    /// total covered row retained by [`Self::qcew_area`].
    ///
    /// # Errors
    /// Returns an error when the area cannot be fetched or its total wage is unavailable.
    pub fn qcew_value(&self, area_fips: &str) -> Result<Observation, Error> {
        let area = self.qcew_area(area_fips)?;
        let row = area
            .row("0", "10")
            .ok_or_else(|| Error("QCEW total row missing".into()))?;
        let value = row
            .avg_wkly_wage
            .ok_or_else(|| Error("QCEW wage value missing".into()))?;
        Ok((value, area.vintage, area.source_url))
    }

    /// Fetches and decodes monthly CES employment for a state or metro area.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, JSON, or missing observations.
    pub fn ces_value(
        &self,
        level: &str,
        geo_id: &str,
        state_id: &str,
    ) -> Result<Observation, Error> {
        let series = ces_series_id(level, geo_id, state_id)?;
        let mut payload = json!({"seriesid":[series]});
        if let Some(key) = &self.api_key {
            payload["registrationKey"] = Value::String(key.clone());
        }
        let (bytes, _) = self.request(LAUS_URL, Some(&payload))?;
        decode_ces(&bytes, &series)
    }

    /// Fetches BLS's national first/second/third over-the-month CES revisions table.
    ///
    /// Values are kept in the table's published unit (thousands of payroll jobs). This
    /// is the monthly sample-estimate revision table, not a benchmark or seasonal
    /// adjustment vintage archive.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, or an unrecognized table layout.
    pub fn ces_payroll_revisions(&self) -> Result<CesPayrollRevisions, Error> {
        // This page is a historical archive; decode it in memory and never put
        // the raw response in the caller's cache.
        let (bytes, source_url) = self.request_uncached(CES_REVISIONS_URL, None)?;
        let rows = decode_ces_payroll_revisions(&bytes)?;
        Ok(CesPayrollRevisions { rows, source_url })
    }

    /// Fetches the BLS revisions dataset from a Rust-readable public mirror.
    ///
    /// The mirror republishes the official BLS seasonally adjusted revisions
    /// table as CSV. It is used only when the official HTML host rejects
    /// the caller's network; the returned source URL remains the official BLS
    /// publication URL for provenance.
    ///
    /// # Errors
    /// Returns an error for transport, HTTP, or malformed CSV responses.
    pub fn ces_payroll_revisions_mirror(&self) -> Result<CesPayrollRevisions, Error> {
        let (bytes, _) = self.request_uncached(CES_REVISIONS_MIRROR_URL, None)?;
        let rows = decode_ces_payroll_revisions_csv(&bytes)?;
        Ok(CesPayrollRevisions {
            rows,
            source_url: CES_REVISIONS_URL.to_owned(),
        })
    }

    fn request(&self, url: &str, body: Option<&Value>) -> Result<(Vec<u8>, String), Error> {
        self.request_inner(url, body, true)
    }

    fn request_uncached(
        &self,
        url: &str,
        body: Option<&Value>,
    ) -> Result<(Vec<u8>, String), Error> {
        self.request_inner(url, body, false)
    }

    fn request_inner(
        &self,
        url: &str,
        body: Option<&Value>,
        allow_cache: bool,
    ) -> Result<(Vec<u8>, String), Error> {
        let identity = body.map_or_else(|| url.to_owned(), |value| format!("{url}:{value}"));
        let path = allow_cache
            .then_some(self.cache_dir.as_ref())
            .flatten()
            .map(|directory| {
                directory.join(format!(
                    "{}.body",
                    hex(&Sha256::digest(identity.as_bytes()))
                ))
            });
        if let Some(path) = &path {
            if let Ok(bytes) = std::fs::read(path) {
                return Ok((bytes, url.to_owned()));
            }
        }
        if self.offline && allow_cache {
            return Err(Error("offline cache miss".into()));
        }
        if self.offline {
            return Err(Error(
                "offline mode cannot fetch uncached BLS revisions table".into(),
            ));
        }
        let mut delay = Duration::from_millis(250);
        for attempt in 0..=RETRY_LIMIT {
            let request = self.request_builder(url, body);
            match request.send() {
                Ok(response) if response.status().is_success() => {
                    let source_url = response.url().to_string();
                    let bytes = response
                        .bytes()
                        .map_err(|error| Error(error.to_string()))?
                        .to_vec();
                    if !allow_cache && bytes.len() > 5_000_000 {
                        return Err(Error(
                            "BLS revisions page exceeded 5 MB response limit".into(),
                        ));
                    }
                    if let Some(path) = path {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let temporary = path.with_extension(format!("tmp.{}", std::process::id()));
                        if std::fs::write(&temporary, &bytes).is_ok() {
                            let _ = std::fs::rename(temporary, path);
                        }
                    }
                    return Ok((bytes, source_url));
                }
                Ok(response) => {
                    let status = response.status();
                    if !(status.as_u16() == 429 || status.is_server_error())
                        || attempt == RETRY_LIMIT
                    {
                        return Err(Error(format!("BLS HTTP status {status}")));
                    }
                }
                Err(error) if attempt == RETRY_LIMIT => return Err(Error(error.to_string())),
                Err(_) => {}
            }
            // Bounded jitter spreads retries while respecting the upstream's access limits.
            let jitter = u64::from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .subsec_millis()
                    % 200,
            );
            thread::sleep(delay + Duration::from_millis(jitter));
            delay = (delay * 2).min(Duration::from_secs(4));
        }
        Err(Error("BLS request retry limit reached".into()))
    }

    fn request_builder(&self, url: &str, body: Option<&Value>) -> RequestBuilder {
        match body {
            Some(payload) => self.http.post(url).json(payload),
            None => self.http.get(url),
        }
    }
}

/// Parses the seasonally adjusted total nonfarm table on the official BLS revisions page.
///
/// The parser locates the table by its stable headings and uses its cell order,
/// rather than relying on table ids or position on the page. Blank and dash
/// estimate cells remain `None`.
///
/// # Errors
/// Returns an error when the expected column headings or any dated table rows are absent.
pub fn decode_ces_payroll_revisions(bytes: &[u8]) -> Result<Vec<CesPayrollRevision>, Error> {
    let html = std::str::from_utf8(bytes)
        .map_err(|error| Error(format!("BLS revisions page is not UTF-8: {error}")))?;
    let rows = html_table_rows(html);
    let mut selected = Vec::new();
    let mut found_header = false;
    let mut saw_seasonally_adjusted_group = false;
    for row in rows {
        let cells = row
            .iter()
            .map(|cell| normalize_cell(cell))
            .collect::<Vec<_>>();
        saw_seasonally_adjusted_group |= cells.iter().any(|cell| cell == "seasonally adjusted");
        if has_revision_headings(&cells) {
            found_header = true;
            saw_seasonally_adjusted_group = false;
            continue;
        }
        if saw_seasonally_adjusted_group && has_estimate_headings(&cells) {
            found_header = true;
            saw_seasonally_adjusted_group = false;
            continue;
        }
        if !found_header || cells.len() < 5 {
            continue;
        }
        if let Some(revision) = parse_revision_row(&cells) {
            selected.push(revision);
        }
    }
    if selected.is_empty() {
        return Err(Error(
            "BLS revisions table headings or dated rows not found".into(),
        ));
    }
    selected.sort_by_key(|row| (row.year, row.month));
    selected.dedup_by_key(|row| (row.year, row.month));
    Ok(selected)
}

/// Parses the mirror's CSV representation of the official BLS revisions table.
///
/// # Errors
/// Returns an error when required columns or dated rows are absent.
pub fn decode_ces_payroll_revisions_csv(bytes: &[u8]) -> Result<Vec<CesPayrollRevision>, Error> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|error| Error(format!("BLS revisions CSV headers: {error}")))?
        .clone();
    let column = |name: &str| {
        headers
            .iter()
            .position(|header| header == name)
            .ok_or_else(|| Error(format!("BLS revisions CSV missing {name} column")))
    };
    let month = column("month")?;
    let first = column("sa_1st_k")?;
    let second = column("sa_2nd_k")?;
    let third = column("sa_3rd_k")?;
    let second_minus_first = column("sa_rev_2nd_1st_k")?;
    let third_minus_second = column("sa_rev_3rd_2nd_k")?;
    let third_minus_first = column("sa_rev_3rd_1st_k")?;
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|error| Error(format!("BLS revisions CSV row: {error}")))?;
        let Some(date) = record.get(month) else {
            continue;
        };
        let Some((year, month)) = parse_csv_month(date) else {
            continue;
        };
        rows.push(CesPayrollRevision {
            year,
            month,
            first: record.get(first).and_then(parse_optional_number),
            second: record.get(second).and_then(parse_optional_number),
            third: record.get(third).and_then(parse_optional_number),
            revision_second_minus_first: record
                .get(second_minus_first)
                .and_then(parse_optional_number),
            revision_third_minus_second: record
                .get(third_minus_second)
                .and_then(parse_optional_number),
            revision_third_minus_first: record
                .get(third_minus_first)
                .and_then(parse_optional_number),
        });
    }
    if rows.is_empty() {
        return Err(Error(
            "BLS revisions CSV contained no dated rows".to_owned(),
        ));
    }
    rows.sort_by_key(|row| (row.year, row.month));
    rows.dedup_by_key(|row| (row.year, row.month));
    Ok(rows)
}

fn parse_csv_month(value: &str) -> Option<(i32, u8)> {
    let (year, month) = value.trim().split_once('-')?;
    let year = year.parse::<i32>().ok()?;
    let month = month.parse::<u8>().ok()?;
    (1900..=2200)
        .contains(&year)
        .then_some((year, month))
        .filter(|(_, month)| (1..=12).contains(month))
}

fn html_table_rows(html: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut in_cell = false;
    let mut index = 0;
    while let Some(relative_start) = html[index..].find('<') {
        let start = index + relative_start;
        if in_cell {
            cell.push_str(&html[index..start]);
        }
        let Some(relative_end) = html[start..].find('>') else {
            break;
        };
        let end = start + relative_end;
        let tag = html[start + 1..end].trim().to_ascii_lowercase();
        let closing = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        match (name, closing) {
            ("tr", false) => row.clear(),
            ("td" | "th", false) => {
                cell.clear();
                in_cell = true;
            }
            ("td" | "th", true) if in_cell => {
                row.push(decode_html_text(&cell));
                in_cell = false;
            }
            ("tr", true) if !row.is_empty() => rows.push(std::mem::take(&mut row)),
            ("br", _) if in_cell => cell.push(' '),
            _ => {}
        }
        index = end + 1;
    }
    rows
}

fn decode_html_text(value: &str) -> String {
    value
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&ndash;", "-")
        .replace("&mdash;", "-")
        .replace("&#8211;", "-")
        .replace("&#8212;", "-")
        .replace("&minus;", "-")
        .replace("&#8722;", "-")
        .replace("&amp;", "&")
        .replace("&sup1;", "1")
        .replace("&#185;", "1")
        .replace("&sup2;", "2")
        .replace("&#178;", "2")
        .replace("&sup3;", "3")
        .replace("&#179;", "3")
}

fn normalize_cell(cell: &str) -> String {
    cell.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|character: char| character == '*' || character == '†')
        .to_ascii_lowercase()
}

fn has_revision_headings(cells: &[String]) -> bool {
    cells.iter().any(|cell| cell == "seasonally adjusted") && has_estimate_headings(cells)
}

fn has_estimate_headings(cells: &[String]) -> bool {
    cells.iter().any(|cell| cell == "1st")
        && cells.iter().any(|cell| cell == "2nd")
        && cells.iter().any(|cell| cell == "3rd")
}

fn parse_revision_row(cells: &[String]) -> Option<CesPayrollRevision> {
    let month_label = cells
        .first()?
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>();
    let month = match month_label.as_str() {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return None,
    };
    let year = cells.get(1)?.parse::<i32>().ok()?;
    if !(1900..=2200).contains(&year) {
        return None;
    }
    Some(CesPayrollRevision {
        year,
        month,
        first: parse_optional_number(cells.get(2)?),
        second: parse_optional_number(cells.get(3)?),
        third: parse_optional_number(cells.get(4)?),
        revision_second_minus_first: cells.get(5).and_then(|cell| parse_optional_number(cell)),
        revision_third_minus_second: cells.get(6).and_then(|cell| parse_optional_number(cell)),
        revision_third_minus_first: cells.get(7).and_then(|cell| parse_optional_number(cell)),
    })
}

fn parse_optional_number(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.is_empty() || value == "-" || value == "--" || value == "—" {
        return None;
    }
    value.replace(',', "").parse().ok()
}

/// Builds a LAUS series identifier for a supported geography and metric suffix.
#[must_use]
pub fn laus_series_id(level: &str, geo_id: &str, metric: &str) -> Option<String> {
    if level == "us" {
        let suffix = match metric {
            "03" => "14000000",
            "04" => "13000000",
            "05" => "12000000",
            "06" => "11000000",
            _ => return None,
        };
        return Some(format!("LNS{suffix}"));
    }
    let (prefix, padding) = match level {
        "county" => ("LAUCN", "00000000"),
        "cbsa" => ("LAUMT", "00000000"),
        "state" => ("LAUST", "00000000000"),
        _ => return None,
    };
    Some(format!("{prefix}{geo_id}{padding}{metric}"))
}

/// Builds the CES series identifier for state or metro nonfarm employment.
///
/// # Errors
/// Returns an error when the requested geography is unsupported.
pub fn ces_series_id(level: &str, geo_id: &str, state_id: &str) -> Result<String, Error> {
    let area = match level {
        "state" => "00000",
        "cbsa" => geo_id,
        _ => return Err(Error("CES serves CBSA and state".into())),
    };
    Ok(format!("SMU{state_id}{area}0000000001"))
}

/// Decodes one BLS LAUS API response, retaining per-series failures.
///
/// # Errors
/// Returns an error when the top-level response is invalid or unsuccessful.
pub fn decode_laus(bytes: &[u8]) -> Result<HashMap<String, Result<Observation, Error>>, Error> {
    let document: Value =
        serde_json::from_slice(bytes).map_err(|error| Error(format!("BLS JSON: {error}")))?;
    if document.get("status").and_then(Value::as_str) != Some("REQUEST_SUCCEEDED") {
        let message = document
            .get("message")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .unwrap_or("no details");
        return Err(Error(format!(
            "BLS API status {}: {message}",
            document
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let series = document
        .pointer("/Results/series")
        .and_then(Value::as_array)
        .ok_or_else(|| Error("BLS response missing series data".into()))?;
    let mut values = HashMap::new();
    for item in series {
        let Some(id) = item.get("seriesID").and_then(Value::as_str) else {
            continue;
        };
        let decoded = (|| {
            let data = item
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| Error("BLS series data missing".into()))?;
            let point = data
                .iter()
                .find(|point| {
                    point
                        .get("period")
                        .and_then(Value::as_str)
                        .is_some_and(|period| period.starts_with('M') && period != "M13")
                })
                .ok_or_else(|| Error("BLS series has no monthly observation".into()))?;
            let number = point
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| Error("BLS value is not a string".into()))?
                .parse::<f64>()
                .map_err(|_| Error("BLS value is not numeric".into()))?;
            let vintage = format!(
                "{} {}",
                point
                    .get("year")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                point
                    .get("periodName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
            );
            Ok((number, vintage, format!("{LAUS_URL}{id}")))
        })();
        values.insert(id.to_owned(), decoded);
    }
    Ok(values)
}

/// Decodes the newest annual or monthly observation for each requested BLS series.
///
/// # Errors
/// Returns an error when the response is invalid or the top-level API request failed.
pub fn decode_series_values(
    bytes: &[u8],
) -> Result<HashMap<String, Result<Observation, Error>>, Error> {
    let document: Value =
        serde_json::from_slice(bytes).map_err(|error| Error(format!("BLS JSON: {error}")))?;
    if document.get("status").and_then(Value::as_str) != Some("REQUEST_SUCCEEDED") {
        let message = document
            .get("message")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .unwrap_or("no details");
        return Err(Error(format!("BLS API unavailable: {message}")));
    }
    let series = document
        .pointer("/Results/series")
        .and_then(Value::as_array)
        .ok_or_else(|| Error("BLS response missing series data".into()))?;
    let mut values = HashMap::with_capacity(series.len());
    for item in series {
        let Some(id) = item.get("seriesID").and_then(Value::as_str) else {
            continue;
        };
        let result = (|| {
            let points = item
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| Error("BLS series data missing".into()))?;
            let point = points
                .iter()
                .find(|point| {
                    point
                        .get("period")
                        .and_then(Value::as_str)
                        .is_some_and(|period| {
                            period == "A01" || (period.starts_with('M') && period != "M13")
                        })
                })
                .ok_or_else(|| Error("BLS series has no monthly or annual observation".into()))?;
            let value = point
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| Error("BLS series value missing".into()))?
                .parse::<f64>()
                .map_err(|_| Error("BLS series value is not numeric".into()))?;
            let year = point
                .get("year")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let period = point
                .get("periodName")
                .and_then(Value::as_str)
                .unwrap_or("Annual");
            Ok((value, format!("{year} {period}"), format!("{LAUS_URL}{id}")))
        })();
        values.insert(id.to_owned(), result);
    }
    Ok(values)
}

/// Decodes all rows in a QCEW area CSV response.
///
/// # Errors
/// Returns an error when required columns or area rows are missing.
pub fn decode_qcew_area(
    bytes: &[u8],
    area_fips: &str,
    source_url: String,
) -> Result<QcewArea, Error> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|error| Error(error.to_string()))?
        .clone();
    let column = |name: &str| {
        headers
            .iter()
            .position(|header| header == name)
            .ok_or_else(|| Error(format!("QCEW response missing {name}")))
    };
    let area_index = column("area_fips")?;
    let own_index = column("own_code")?;
    let industry_index = column("industry_code")?;
    let year_index = column("year")?;
    let quarter_index = column("qtr")?;
    let disclosure_index = column("disclosure_code")?;
    let estabs_index = column("qtrly_estabs")?;
    let employment_index = column("month3_emplvl")?;
    let lq_disclosure_index = column("lq_disclosure_code")?;
    let lq_employment_index = column("lq_month3_emplvl")?;
    let wage_index = column("avg_wkly_wage")?;
    let rows = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| Error(error.to_string()))?;
    let rows = rows
        .iter()
        .filter(|row| row.get(area_index) == Some(area_fips))
        .map(|row| QcewRow {
            area_fips: field(row, area_index),
            own_code: field(row, own_index),
            industry_code: field(row, industry_index),
            year: field(row, year_index),
            quarter: field(row, quarter_index),
            disclosure_code: optional_field(row, disclosure_index),
            qtrly_estabs: optional_number(row, estabs_index),
            month3_emplvl: optional_number(row, employment_index),
            lq_disclosure_code: optional_field(row, lq_disclosure_index),
            lq_month3_emplvl: optional_number(row, lq_employment_index),
            avg_wkly_wage: optional_number(row, wage_index),
        })
        .collect::<Vec<_>>();
    let first = rows
        .first()
        .ok_or_else(|| Error("QCEW area file has no rows".into()))?;
    let vintage = format!("{} Q{}", first.year, first.quarter);
    Ok(QcewArea {
        rows,
        vintage,
        source_url,
    })
}

/// Decodes the selected total row from a QCEW CSV response.
///
/// # Errors
/// Returns an error when required columns, the total row, or its wage are missing.
pub fn decode_qcew(
    bytes: &[u8],
    area_fips: &str,
    source_url: String,
) -> Result<Observation, Error> {
    let area = decode_qcew_area(bytes, area_fips, source_url)?;
    let row = area
        .row("0", "10")
        .ok_or_else(|| Error("QCEW total row missing".into()))?;
    let value = row
        .avg_wkly_wage
        .ok_or_else(|| Error("QCEW wage value missing".into()))?;
    Ok((value, area.vintage, area.source_url))
}

fn field(row: &csv::StringRecord, index: usize) -> String {
    row.get(index).unwrap_or_default().to_owned()
}

fn optional_field(row: &csv::StringRecord, index: usize) -> Option<String> {
    let value = row.get(index).unwrap_or_default().trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn optional_number(row: &csv::StringRecord, index: usize) -> Option<f64> {
    row.get(index)
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "-")
        .and_then(|value| value.parse::<f64>().ok())
}

fn is_not_found(error: &Error) -> bool {
    error.0.starts_with("BLS HTTP status 404")
}

fn qcew_period_candidates(now: std::time::SystemTime) -> [(i32, u8); 2] {
    let seconds = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = i64::try_from(seconds)
        .unwrap_or_else(|_| unreachable!("current Unix timestamp fits in i64"))
        / 86_400;
    let (year, month, _) = civil_from_days(days);
    let quarter = i32::try_from((month - 1) / 3 + 1)
        .unwrap_or_else(|_| unreachable!("calendar month fits in i32"));
    qcew_period_candidates_for(year, quarter)
}

fn qcew_period_candidates_for(year: i32, quarter: i32) -> [(i32, u8); 2] {
    [
        qcew_period(year, quarter, -2),
        qcew_period(year, quarter, -3),
    ]
}

fn qcew_period(year: i32, quarter: i32, offset: i32) -> (i32, u8) {
    let absolute = year * 4 + quarter - 1 + offset;
    let adjusted_year = absolute.div_euclid(4);
    let adjusted_quarter = u8::try_from(absolute.rem_euclid(4) + 1)
        .unwrap_or_else(|_| unreachable!("quarter is in the range one through four"));
    (adjusted_year, adjusted_quarter)
}

// Gregorian calendar conversion from Unix days; keeping this local avoids a
// date dependency for the two values needed to select a QCEW release.
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (
        i32::try_from(year).unwrap_or_else(|_| unreachable!("calendar year fits in i32")),
        u32::try_from(month).unwrap_or_else(|_| unreachable!("calendar month is positive")),
        u32::try_from(day).unwrap_or_else(|_| unreachable!("calendar day is positive")),
    )
}

/// Decodes a CES monthly series and converts employment from thousands to persons.
///
/// # Errors
/// Returns an error when the response is invalid or has no monthly value.
pub fn decode_ces(bytes: &[u8], series_id: &str) -> Result<Observation, Error> {
    let document: Value =
        serde_json::from_slice(bytes).map_err(|error| Error(format!("BLS JSON: {error}")))?;
    if document.get("status").and_then(Value::as_str) != Some("REQUEST_SUCCEEDED") {
        let message = document
            .get("message")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .unwrap_or("no details");
        return Err(Error(format!("BLS API unavailable: {message}")));
    }
    let point = document
        .pointer("/Results/series/0/data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter().find(|point| {
                point
                    .get("period")
                    .and_then(Value::as_str)
                    .is_some_and(|period| period.starts_with('M') && period != "M13")
            })
        })
        .ok_or_else(|| Error("CES series has no monthly observation".into()))?;
    let value = point
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| Error("CES value missing".into()))?
        .parse::<f64>()
        .map_err(|_| Error("CES value is not numeric".into()))?
        * 1000.0;
    let vintage = format!(
        "{} {}",
        point
            .get("year")
            .and_then(Value::as_str)
            .unwrap_or("unknown"),
        point
            .get("periodName")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    Ok((value, vintage, format!("{LAUS_URL}{series_id}")))
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes.iter().fold(
        String::with_capacity(bytes.len() * 2),
        |mut output, byte| {
            let _ = write!(output, "{byte:02x}");
            output
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_latest_monthly_and_annual_published_series() {
        let body = br#"{
            "status":"REQUEST_SUCCEEDED",
            "Results":{"series":[
                {"seriesID":"LNS14000000","data":[
                    {"year":"2026","period":"M13","periodName":"Annual","value":"99"},
                    {"year":"2026","period":"M11","periodName":"November","value":"4.0"},
                    {"year":"2026","period":"M10","periodName":"October","value":"4.1"}]},
                {"seriesID":"TUU10101AA01013951","data":[
                    {"year":"2025","period":"A01","periodName":"Annual","value":"0.58"}]}
            ]}
        }"#;
        let decoded = decode_series_values(body).expect("valid BLS response");
        assert_eq!(
            decoded
                .get("LNS14000000")
                .and_then(|result| result.as_ref().ok())
                .unwrap(),
            &(
                4.0,
                "2026 November".into(),
                format!("{LAUS_URL}LNS14000000")
            )
        );
        assert_eq!(
            decoded
                .get("TUU10101AA01013951")
                .and_then(|result| result.as_ref().ok())
                .unwrap(),
            &(
                0.58,
                "2025 Annual".into(),
                format!("{LAUS_URL}TUU10101AA01013951")
            )
        );
    }

    #[test]
    fn decodes_synthetic_laus_fixture_and_skips_thirteenth_month() {
        let decoded = decode_laus(include_bytes!("../tests/fixtures/laus.json"))
            .expect("fixture should decode");
        assert_eq!(
            decoded["TEST00000000000003"]
                .as_ref()
                .expect("series observation")
                .0,
            8.7
        );
    }

    #[test]
    fn decodes_synthetic_qcew_fixture() {
        let area = decode_qcew_area(
            include_bytes!("../tests/fixtures/qcew.csv"),
            "99999",
            "fixture".into(),
        )
        .expect("fixture should decode");
        assert_eq!(area.vintage, "2099 Q4");
        assert_eq!(
            area.row("5", "10").and_then(|row| row.month3_emplvl),
            Some(4321.0)
        );
        assert_eq!(
            area.row("5", "31-33")
                .and_then(|row| row.disclosure_code.as_deref()),
            Some("N")
        );
        let result = decode_qcew(
            include_bytes!("../tests/fixtures/qcew.csv"),
            "99999",
            "fixture".into(),
        )
        .expect("total fixture row should decode");
        assert_eq!(result.0, 1234.0);
    }

    #[test]
    fn selects_current_expected_qcew_release_and_one_prior_quarter() {
        assert_eq!(qcew_period_candidates_for(2026, 4), [(2026, 2), (2026, 1)]);
    }

    #[test]
    fn decodes_synthetic_ces_fixture_and_converts_units() {
        let decoded = decode_ces(
            include_bytes!("../tests/fixtures/ces.json"),
            "SMU12000000000000001",
        )
        .expect("CES fixture should decode");
        assert_eq!(decoded.0, 123_000.0);
        assert_eq!(decoded.1, "2099 January");
    }

    #[test]
    fn builds_series_ids_for_supported_endpoints() {
        assert_eq!(
            laus_series_id("county", "99999", "03").as_deref(),
            Some("LAUCN999990000000003")
        );
        assert_eq!(
            laus_series_id("state", "34", "03").as_deref(),
            Some("LAUST340000000000003")
        );
        assert_eq!(
            ces_series_id("state", "12", "12").expect("state series"),
            "SMU12000000000000001"
        );
    }

    #[test]
    fn debug_output_redacts_api_key() {
        let client =
            Client::new(Some("synthetic-secret".into()), None).expect("client should build");
        let debug = format!("{client:?}");
        assert!(
            !debug.contains("synthetic-secret"),
            "debug output must redact credentials"
        );
        assert!(
            debug.contains("[redacted]"),
            "debug output should make redaction visible"
        );
    }

    #[test]
    #[ignore = "requires live BLS endpoints"]
    fn live_bls_keyed_endpoints() {
        // The key comes from the environment.
        let Ok(key) = std::env::var("BLS_API_KEY") else {
            eprintln!("credential_missing");
            return;
        };
        let client = Client::new(Some(key), None).expect("client");
        let _ = client
            .laus_values(&["LNS14000000".into()])
            .expect("LAUS live request");
        let _ = client
            .ces_value("state", "12", "12")
            .expect("CES live request");
        let _ = client.qcew_value("99999").expect("QCEW live request");
    }
}
