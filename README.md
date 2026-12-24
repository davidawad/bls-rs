# bls-rs

Read US jobs, unemployment, wage and price series from the Bureau of Labor Statistics as Rust values, with or without an API key.

![Series decoded from an invented response](docs/showcase/showcase.png)

*Real output on invented sample data; more in [docs/showcase.md](docs/showcase.md).*

## Install

```toml
[dependencies]
bls = { git = "https://github.com/davidawad/bls-rs", tag = "v0.1.0" }
```

## Usage

The same flow is compiled from [`examples/basic.rs`](examples/basic.rs):

```rust,no_run
use bls::Client;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::from_env()?;
    let rows = client.laus_values(&["LNS14000000".to_owned()])?;
    for (id, result) in rows {
        if let Ok((value, period, source)) = result {
            println!("{id}: {value} ({period}) from {source}");
        }
    }
    Ok(())
}
```

`Client::new(Some(api_key), Some(cache_dir))` accepts a caller-supplied key and optional cache directory. `Client::from_env()` reads `BLS_API_KEY`; it does not select a cache directory. Set `BLS_DATA_OFFLINE=1` to read from the configured cache only. Credentials are never logged.

## Coverage

| Upstream endpoint or file | Supported access |
| --- | --- |
| BLS Public Data API v2 time series | Batched LAUS series requests and CES series requests; monthly observation decoding |
| QCEW Open Data area CSV | County/state area-file retrieval with ownership, industry, employment, establishments, LQ and wage decoding |
| CES monthly revisions table | National seasonally adjusted total nonfarm first, second, third estimates and published revision columns, 1979 onward |

The client constructs LAUS county, CBSA, state, and national identifiers. CES employment supports state and CBSA identifiers. QCEW requests the newest expected published quarter and falls back one quarter on HTTP 404; `qcew_area` retains `own_code`, `industry_code`, `month3_emplvl`, `qtrly_estabs`, `lq_month3_emplvl`, disclosure codes and average weekly wage. Calls use blocking `reqwest` with rustls, a 90-second request timeout, an optional caller-owned SHA-256 cache, and bounded jittered retries for transport errors, HTTP 429 and server errors. The CES revisions reader fetches `https://www.bls.gov/web/empsit/cesnaicsrev.htm`, identifies its seasonally adjusted table from headings, parses source revision cells as optional values, and keeps the full HTML in memory only: historical bulk content is neither cached nor persisted.

## Any other BLS series

The client also exposes `Client::series_values` for mixed BLS public time
series, including annual ATUS and monthly CPS, CES and JOLTS observations.
It retains the latest valid `A01` or monthly period, skips the annual-summary
`M13` pseudo-period, and returns the source-native numeric value and reference
period. BLS API v2 endpoint: <https://api.bls.gov/publicAPI/v2/timeseries/data/>.

## All counties at once

`Client::laus_all` downloads the national county or state unemployment file in one request. www.bls.gov refuses requests without a contact, so set `BLS_USER_AGENT` to a name and email address first; the crate sends it to BLS and nowhere else.

## BLS terms

Terms read 2026-11-22. This is a summary of the linked BLS pages, not a replacement for them.

| Question | BLS terms summary |
| --- | --- |
| Automated access allowed? | The public API is documented for users; the terms do not prohibit automated access. BLS may limit calls or block users who exceed or circumvent limits. |
| Redistribution of data | BLS says its published material is public domain, excluding previously copyrighted photos and illustrations. The API terms say downloaded data have no end-use controls. |
| Attribution required? | Cite BLS as the source and include the date data were accessed. State that BLS cannot vouch for post-retrieval data or analyses. Do not use the BLS logo. |
| Rate limits | BLS may set access/call limits; the terms provide no fixed numeric rate. Respect API responses and do not evade limits. |

Sources: [BLS Copyright Information](https://www.bls.gov/opub/copyright-information.htm) and [BLS Developers Terms of Service](https://www.bls.gov/developers/termsOfService.htm).

The CES revision page is also subject to BLS access controls. On 2026-11-27 it returned HTTP 403 (Akamai bot denial) from a cloud network; the reader does not retry around that denial or use a proxy. The official data are public domain subject to the attribution terms above. This page's three monthly sample-estimate vintages do not represent later benchmark, seasonal-adjustment, or other historical updates.

## Related crates

[`motosan-finance-bls`](https://crates.io/crates/motosan-finance-bls) reads BLS series asynchronously as part of the motosan-finance SDK. This crate is a small blocking client that stands alone and adds the QCEW files, the all-county unemployment file and the payroll revisions table. Checked on crates.io 2026-12-24.

## License

GPL-3.0-or-later; see [LICENSE](LICENSE). Unofficial client, not affiliated with or endorsed by the Bureau of Labor Statistics.
