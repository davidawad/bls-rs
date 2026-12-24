use bls::Client;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(key("BLS_API_KEY").ok(), None)?;
    let series = vec!["LNS14000000".to_owned()];
    for (series_id, observation) in client.laus_values(&series)? {
        match observation {
            Ok((value, vintage, source)) => {
                println!("{series_id}: {value} for {vintage} ({source})");
            }
            Err(error) => eprintln!("{series_id}: {error}"),
        }
    }
    Ok(())
}

/// `name` from the environment.
fn key(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|why| format!("{name}: {why}"))
}
