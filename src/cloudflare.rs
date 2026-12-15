use crate::config::DnsConfig;
use colored::*;
use log::info;
use reqwest::Client;
use serde::Deserialize;
use serde::Serialize;
use std::collections::HashMap;
use std::error::Error;
use std::sync::{Mutex, OnceLock};
use tokio::sync::OnceCell;

static HTTP: OnceCell<Client> = OnceCell::const_new();
static RECORD_IDS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

const API: &str = "https://api.cloudflare.com/client/v4";

#[derive(Deserialize)]
struct CfResponse<T> {
    success: bool,
    errors: Vec<CfMessage>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct CfMessage {
    message: String,
}

#[derive(Deserialize)]
struct DnsRecord {
    id: String,
    content: String,
}

async fn http() -> &'static Client {
    HTTP.get_or_init(|| async { Client::new() }).await
}

fn record_ids() -> &'static Mutex<HashMap<String, String>> {
    RECORD_IDS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn api_error(errors: &[CfMessage]) -> String {
    if errors.is_empty() {
        "Cloudflare API request failed".to_string()
    } else {
        errors
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn cache_record_id(domain: &str, id: String) {
    record_ids().lock().unwrap().insert(domain.to_string(), id);
}

fn clear_record_id(domain: &str) {
    record_ids().lock().unwrap().remove(domain);
}

#[derive(Serialize)]
struct RecordUpdate<'a> {
    content: &'a str,
    ttl: u32,
}

async fn fetch_record(dns_config: &DnsConfig) -> Result<DnsRecord, Box<dyn Error>> {
    let cf = dns_config
        .cloudflare
        .as_ref()
        .ok_or("Cloudflare config missing")?;
    let url = format!("{API}/zones/{}/dns_records", cf.zone_id);
    let response = http()
        .await
        .get(url)
        .bearer_auth(&cf.api_token)
        .query(&[("type", "A"), ("name", cf.record_name.as_str())])
        .send()
        .await?;

    let status = response.status();
    let body: CfResponse<Vec<DnsRecord>> = response.json().await?;
    if !status.is_success() || !body.success {
        clear_record_id(&dns_config.domain);
        return Err(api_error(&body.errors).into());
    }

    match body.result.and_then(|records| records.into_iter().next()) {
        Some(record) => {
            cache_record_id(&dns_config.domain, record.id.clone());
            Ok(record)
        }
        None => {
            clear_record_id(&dns_config.domain);
            Err(format!(
                "A record {} not found in zone {}",
                cf.record_name, cf.zone_id
            )
            .into())
        }
    }
}

pub async fn get_ip(dns_config: &DnsConfig) -> Result<String, Box<dyn Error>> {
    Ok(fetch_record(dns_config).await?.content)
}

pub async fn update_record(dns_config: &DnsConfig, ipv4: &str) -> Result<(), Box<dyn Error>> {
    let cf = dns_config
        .cloudflare
        .as_ref()
        .ok_or("Cloudflare config missing")?;

    let record_id = {
        let cached = record_ids()
            .lock()
            .unwrap()
            .get(&dns_config.domain)
            .cloned();
        match cached {
            Some(id) => id,
            None => fetch_record(dns_config).await?.id,
        }
    };

    let url = format!("{API}/zones/{}/dns_records/{record_id}", cf.zone_id);
    let response = http()
        .await
        .patch(url)
        .bearer_auth(&cf.api_token)
        .json(&RecordUpdate {
            content: ipv4,
            ttl: cf.record_ttl,
        })
        .send()
        .await?;

    let status = response.status();
    let body: CfResponse<DnsRecord> = response.json().await?;
    if !status.is_success() || !body.success {
        clear_record_id(&dns_config.domain);
        return Err(api_error(&body.errors).into());
    }

    if let Some(record) = body.result {
        cache_record_id(&dns_config.domain, record.id);
    }

    info!(
        "Dns record {} on zone {} updated to {}",
        cf.record_name.bold(),
        cf.zone_id.bold(),
        ipv4.bold().green()
    );
    Ok(())
}
