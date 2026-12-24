//! Every county's or state's latest LAUS month from BLS's national files
//!: the 14-month county workbook and the statewide unadjusted
//! time-series file, one download each instead of one API series per place.

use crate::Error;
use calamine::{open_workbook_auto_from_rs, Data, Reader};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

/// Every county's last 14 months (`laucntycur14.xlsx` inside the zip).
pub const LAUS_COUNTY_URL: &str = "https://www.bls.gov/web/metro/laucntycur14.zip";
/// Every state's unadjusted LAUS series (`LAUST...`), full history.
pub const LAUS_STATE_URL: &str = "https://download.bls.gov/pub/time.series/la/la.data.2.AllStatesU";

/// One place's latest month per LAUS measure code (`03` rate, `04`
/// unemployed, `05` employed, `06` labor force): value and its vintage
/// (`2026 September`, the API's `year periodName`).
pub type LausPlace = BTreeMap<String, (f64, String)>;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn vintage(year: u16, month: u8) -> String {
    let name = MONTHS
        .get(usize::from(month).saturating_sub(1))
        .copied()
        .unwrap_or("");
    format!("{year} {name}")
}

fn keep_latest(
    place: &mut BTreeMap<String, (u16, u8, f64)>,
    measure: &str,
    year: u16,
    month: u8,
    value: f64,
) {
    let entry = place
        .entry(measure.to_owned())
        .or_insert((year, month, value));
    if (year, month) >= (entry.0, entry.1) {
        *entry = (year, month, value);
    }
}

fn finish(
    latest: BTreeMap<String, BTreeMap<String, (u16, u8, f64)>>,
) -> BTreeMap<String, LausPlace> {
    latest
        .into_iter()
        .map(|(fips, measures)| {
            let measures = measures
                .into_iter()
                .map(|(measure, (year, month, value))| (measure, (value, vintage(year, month))))
                .collect();
            (fips, measures)
        })
        .collect()
}

/// Decodes the county workbook archive: county FIPS -> latest month per
/// measure. A dash (no data, e.g. the 2025 lapse) is skipped, so each
/// measure's latest month is its latest published one.
///
/// # Errors
/// Returns an error when the archive, workbook or header row is malformed.
pub fn decode_laus_county_archive(bytes: &[u8]) -> Result<BTreeMap<String, LausPlace>, Error> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| Error(error.to_string()))?;
    let index = (0..archive.len())
        .find(|index| {
            archive.by_index(*index).is_ok_and(|file| {
                file.name()
                    .is_ok_and(|name| name.to_ascii_lowercase().ends_with(".xlsx"))
            })
        })
        .ok_or_else(|| Error("LAUS county archive has no workbook".into()))?;
    let mut workbook_bytes = Vec::new();
    archive
        .by_index(index)
        .map_err(|error| Error(error.to_string()))?
        .read_to_end(&mut workbook_bytes)
        .map_err(|error| Error(error.to_string()))?;
    let mut workbook = open_workbook_auto_from_rs(Cursor::new(workbook_bytes))
        .map_err(|error| Error(error.to_string()))?;
    let sheet = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| Error("LAUS county workbook has no sheets".into()))?;
    let range = workbook
        .worksheet_range(&sheet)
        .map_err(|error| Error(error.to_string()))?;
    let rows: Vec<&[Data]> = range.rows().collect();
    let header = rows
        .iter()
        .position(|row| {
            row.iter()
                .any(|cell| *cell == Data::String("State FIPS Code".into()))
        })
        .ok_or_else(|| Error("LAUS county header row missing".into()))?;
    let column = |name: &str| {
        rows[header]
            .iter()
            .position(|cell| cell.to_string().starts_with(name))
            .ok_or_else(|| Error(format!("LAUS county column {name} missing")))
    };
    let (state, county, period) = (
        column("State FIPS")?,
        column("County FIPS")?,
        column("Period")?,
    );
    let measures = [
        ("06", column("Labor Force")?),
        ("05", column("Employed")?),
        ("04", column("Unemployed")?),
        (
            "03",
            column("Unemploy-ment Rate").or_else(|_| column("Unemployment Rate"))?,
        ),
    ];
    let mut latest = BTreeMap::<String, BTreeMap<String, (u16, u8, f64)>>::new();
    for row in rows.iter().skip(header + 1) {
        let text = |index: usize| row.get(index).map_or_else(String::new, ToString::to_string);
        let (state, county) = (text(state), text(county));
        if state.len() != 2 || county.len() != 3 {
            continue;
        }
        let Some((year, month)) = month_year(&text(period)) else {
            continue;
        };
        let place = latest.entry(format!("{state}{county}")).or_default();
        for (measure, index) in measures {
            let value = match row.get(index) {
                Some(Data::Float(value)) => Some(*value),
                Some(Data::Int(value)) => value.to_string().parse().ok(),
                Some(cell) => cell.to_string().replace(',', "").trim().parse().ok(),
                None => None,
            };
            if let Some(value) = value {
                keep_latest(place, measure, year, month, value);
            }
        }
    }
    Ok(finish(latest))
}

/// `Sep-25` (or `Sep-25 p`, preliminary) as `(2025, 9)`.
fn month_year(period: &str) -> Option<(u16, u8)> {
    let (month, year) = period.trim().get(..6)?.split_once('-')?;
    let month = MONTHS.iter().position(|name| name.starts_with(month))?;
    let year = 2000 + year.parse::<u16>().ok()?;
    Some((year, u8::try_from(month + 1).ok()?))
}

/// Decodes the statewide unadjusted series file: state FIPS -> latest
/// monthly (`M01`..`M12`) value per measure.
///
/// # Errors
/// Returns an error when the file has no header row.
pub fn decode_laus_state_file(bytes: &[u8]) -> Result<BTreeMap<String, LausPlace>, Error> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    if !lines
        .next()
        .is_some_and(|header| header.starts_with("series_id"))
    {
        return Err(Error("LAUS state file has no series_id header".into()));
    }
    let mut latest = BTreeMap::<String, BTreeMap<String, (u16, u8, f64)>>::new();
    for line in lines {
        let mut fields = line.split('\t').map(str::trim);
        let (Some(series), Some(year), Some(period), Some(value)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // LAUST + state FIPS + 11 zeros + measure code (laus_series_id).
        let (Some(fips), Some(measure)) = (series.get(5..7), series.get(18..20)) else {
            continue;
        };
        if !series.starts_with("LAUST") || series.len() != 20 {
            continue;
        }
        let (Ok(year), Some(Ok(month)), Ok(value)) = (
            year.parse::<u16>(),
            period.strip_prefix('M').map(str::parse::<u8>),
            value.parse::<f64>(),
        ) else {
            continue;
        };
        if !(1..=12).contains(&month) {
            continue;
        }
        keep_latest(
            latest.entry(fips.to_owned()).or_default(),
            measure,
            year,
            month,
            value,
        );
    }
    Ok(finish(latest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_file_keeps_each_measures_latest_month_and_skips_annual_averages() {
        let file = "series_id\tyear\tperiod\tvalue\tfootnote_codes\n\
            LAUST260000000000003\t2026\tM09\t5.1\t\n\
            LAUST260000000000003\t2026\tM10\t5.3\tP\n\
            LAUST260000000000003\t2026\tM13\t4.9\t\n\
            LAUST260000000000006\t2026\tM09\t5000000\t\n\
            LAUST260000000000006\t2026\tM10\t-\t\n";
        let states = decode_laus_state_file(file.as_bytes()).expect("decodes");
        assert_eq!(states["26"]["03"], (5.3, "2026 October".to_owned()));
        assert_eq!(
            states["26"]["06"],
            (5_000_000.0, "2026 September".to_owned())
        );
    }

    #[test]
    #[ignore = "downloads the live BLS LAUS national files"]
    fn live_national_files_cover_every_county_and_state() {
        if std::env::var("BLS_USER_AGENT").is_err() {
            println!("contact_missing: BLS_USER_AGENT");
            return;
        }
        let client = crate::Client::new(None, None).expect("client");
        let (counties, _) = client.laus_all("county").expect("county file");
        assert!(counties.len() > 3_000, "{}", counties.len());
        assert!(counties["26163"].contains_key("03"));
        let (states, _) = client.laus_all("state").expect("state file");
        assert!(states.len() >= 51, "{}", states.len());
        println!("26163 {:?}\n26 {:?}", counties["26163"], states["26"]);
    }

    #[test]
    fn county_periods_parse_with_or_without_the_preliminary_mark() {
        assert_eq!(month_year("Sep-25"), Some((2025, 9)));
        assert_eq!(month_year("Oct-26 p"), Some((2026, 10)));
        assert_eq!(month_year("Total"), None);
    }
}
