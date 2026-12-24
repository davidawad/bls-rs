use bls::{
    decode_ces, decode_ces_payroll_revisions, decode_ces_payroll_revisions_csv, decode_laus,
    decode_qcew,
};

#[test]
fn decodes_upstream_shaped_synthetic_fixtures() {
    let laus = decode_laus(include_bytes!("fixtures/laus.json")).expect("synthetic LAUS fixture");
    let observation = laus["TEST00000000000003"]
        .as_ref()
        .expect("monthly observation");
    assert_eq!(observation.0, 8.7);
    assert_eq!(observation.1, "2099 January");

    let qcew = decode_qcew(
        include_bytes!("fixtures/qcew.csv"),
        "99999",
        "fixture-url".to_owned(),
    )
    .expect("synthetic QCEW fixture");
    assert_eq!(qcew.0, 1234.0);
    assert_eq!(qcew.2, "fixture-url");

    let ces = decode_ces(include_bytes!("fixtures/ces.json"), "SMU12000000000000001")
        .expect("synthetic CES fixture");
    assert_eq!(ces.0, 123_000.0);
}

#[test]
fn decodes_ces_payroll_revision_table_across_years_and_preserves_missing_estimates() {
    let revisions =
        decode_ces_payroll_revisions(include_bytes!("fixtures/ces-payroll-revisions.html"))
            .expect("BLS-shaped revisions fixture");
    assert_eq!(revisions.len(), 4);
    assert_eq!((revisions[0].year, revisions[0].month), (2024, 12));
    assert_eq!(revisions[0].third, Some(323.0));
    assert_eq!((revisions[1].year, revisions[1].month), (2025, 1));
    assert_eq!(revisions[1].first, Some(143.0));
    assert_eq!(revisions[1].third, Some(102.0));
    assert_eq!(revisions[1].revision_third_minus_first, Some(-41.0));
    assert_eq!(revisions[1].revision_second_minus_first, Some(-32.0));
    assert_eq!((revisions[2].year, revisions[2].month), (2025, 2));
    assert_eq!(revisions[2].first, Some(151.0));
    assert_eq!(revisions[2].third, None);
    assert_eq!((revisions[3].year, revisions[3].month), (2025, 3));
    assert_eq!(revisions[3].first, Some(99.0));
    assert_eq!(revisions[3].second, None);
    assert_eq!(revisions[3].revision_third_minus_first, None);
}

#[test]
fn only_an_explicit_http_403_is_reported_as_forbidden() {
    let forbidden = bls::Error::from("BLS HTTP status 403 Forbidden");
    let malformed = bls::Error::from("BLS revisions table headings or dated rows not found");
    let denied_otherwise = bls::Error::from("BLS HTTP status 429 Too Many Requests");
    assert!(forbidden.is_http_forbidden());
    assert!(!malformed.is_http_forbidden());
    assert!(!denied_otherwise.is_http_forbidden());
}

#[test]
fn browser_dom_tables_keep_seasonal_adjustment_columns_and_blank_cells() {
    let html = r"<table>
      <caption>Nonfarm Payroll Employment: Revisions between over-the-month estimates, 2026</caption>
      <tr><th>Seasonally adjusted</th></tr>
      <tr><th>Month</th><th>Year</th><th>1st</th><th>2nd</th><th>3rd</th><th>2nd - 1st</th><th>3rd - 2nd</th><th>3rd - 1st</th></tr>
      <tr><td>Aug.</td><td>2026</td><td>162</td><td>133</td><td>186*</td><td>-29</td><td>53</td><td>24†</td></tr>
      <tr><td>Sep.</td><td>2026</td><td>29</td><td>60</td><td></td><td>31</td><td></td><td></td></tr>
      <tr><td>Oct.</td><td>2026</td><td>165</td><td></td><td></td><td></td><td></td><td></td></tr>
      <tr><th>Not seasonally adjusted</th></tr>
      <tr><th>Month</th><th>Year</th><th>1st</th><th>2nd</th><th>3rd</th><th>2nd - 1st</th><th>3rd - 2nd</th><th>3rd - 1st</th></tr>
      <tr><td>Aug.</td><td>2026</td><td>999</td><td>999</td><td>999</td><td>0</td><td>0</td><td>0</td></tr>
    </table>
    <table><caption>Nonfarm Payroll Employment: Revisions between over-the-month estimates, 2025</caption>
      <tr><th>Seasonally adjusted</th></tr>
      <tr><th>Month</th><th>Year</th><th>1st</th><th>2nd</th><th>3rd</th><th>2nd - 1st</th><th>3rd - 2nd</th><th>3rd - 1st</th></tr>
      <tr><td>Jan.</td><td>2025</td><td>143</td><td>111</td><td>102</td><td>-32</td><td>-9</td><td>-41</td></tr>
    </table>";
    let rows = decode_ces_payroll_revisions(html.as_bytes()).expect("selected DOM table headers");
    assert_eq!(rows.len(), 4);
    assert_eq!((rows[0].year, rows[0].month), (2025, 1));
    assert_eq!(rows[0].revision_third_minus_first, Some(-41.0));
    assert_eq!((rows[1].year, rows[1].month), (2026, 8));
    assert_eq!(rows[1].first, Some(162.0));
    assert_eq!(rows[1].revision_third_minus_first, Some(24.0));
    assert_eq!(rows[2].third, None);
    assert_eq!(rows[3].second, None);
}

#[test]
fn decodes_rust_mirror_csv_and_keeps_blank_estimates_unavailable() {
    let csv = b"month,first_release_date,sa_1st_k,sa_2nd_k,sa_3rd_k,sa_rev_2nd_1st_k,sa_rev_3rd_2nd_k,sa_rev_3rd_1st_k\n2026-08,2026-09-04,162,133,186,-29,53,24\n2026-09,2026-10-02,29,60,,,31,\n2026-10,2026-11-06,165,,,,,\n";
    let rows = decode_ces_payroll_revisions_csv(csv).expect("mirror CSV");
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].year, rows[0].month), (2026, 8));
    assert_eq!(
        (
            rows[0].first,
            rows[0].second,
            rows[0].third,
            rows[0].revision_third_minus_first,
        ),
        (Some(162.0), Some(133.0), Some(186.0), Some(24.0))
    );
    assert_eq!(rows[1].third, None);
    assert_eq!(rows[2].second, None);
}

#[test]
#[ignore = "requires live keyless BLS QCEW endpoint"]
fn live_bls_public_data_endpoint_returns_area_rows() {
    let client = bls::Client::new(None, None).expect("BLS client");
    let area = client.qcew_area("36061").expect("live BLS QCEW area");
    assert_ne!(area.rows.as_slice(), &[]);
    assert!(area
        .source_url
        .starts_with("https://data.bls.gov/cew/data/api/"));
    eprintln!(
        "live BLS QCEW: area=36061 vintage={} url={}",
        area.vintage, area.source_url
    );
}
