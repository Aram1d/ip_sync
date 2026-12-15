mod cli_args;
mod cloudflare;
mod config;
mod ip_utils;
mod logger;
mod route53;
mod utils;
use colored::*;
use config::get_config;
use ip_utils::{get_actual_ip, get_domain_ip};
use std::error::Error;
use utils::format_error_chain;

use log::{error, info, warn};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    logger::init_logger();

    if *cli_args::get_args()
        .get_one::<bool>("gen-conf")
        .unwrap_or(&false)
    {
        println!("{}", config::DEFAULT_CONFIG);
        return Ok(());
    }

    let config = get_config();
    info!("Starting watching ip changes");

    loop {
        let actual_ip = match get_actual_ip(
            config.general.unifi_api_key.as_deref().unwrap_or(""),
            config.general.unifi_cert_sha256.as_deref(),
        )
        .await
        {
            Ok(ip) => ip,
            Err(e) => {
                error!(
                    "Failed to get current IP: {}",
                    format_error_chain(e.as_ref())
                );
                std::thread::sleep(std::time::Duration::from_secs(config.general.poll_interval));
                continue;
            }
        };

        for dns_config in &config.dns {
            match async {
                let domain_ip = get_domain_ip(&dns_config.domain)
                    .await
                    .map_err(utils::map_prefixed_err("Failed to get domain IP:"))?;

                if actual_ip == domain_ip {
                    info!(
                        "IP is sync ({}) for {}, skipping...",
                        actual_ip.bold(),
                        dns_config.domain.bold()
                    );
                } else {
                    warn!(
                        "Actual ({}) differs from domain ({}), checking...",
                        actual_ip.bold(),
                        domain_ip.bold().red()
                    );

                    let dns_record_ip = match (&dns_config.aws, &dns_config.cloudflare) {
                        (Some(_), None) => route53::get_ip(dns_config).await?,
                        (None, Some(_)) => cloudflare::get_ip(dns_config).await?,
                        _ => {
                            return Err("dns entry must set exactly one of aws or cloudflare".into())
                        }
                    };

                    if dns_record_ip == actual_ip {
                        info!(
                            "IP is sync ({}) for {}, wait for propagation...",
                            actual_ip.bold(),
                            dns_config.domain.bold()
                        );
                    } else {
                        warn!(
                            "DNS record for {} is stale ({}), updating to {}...",
                            dns_config.domain.bold(),
                            dns_record_ip.bold().red(),
                            actual_ip.bold().green(),
                        );
                        match (&dns_config.aws, &dns_config.cloudflare) {
                            (Some(_), None) => {
                                route53::update_record(dns_config, &actual_ip).await?
                            }
                            (None, Some(_)) => {
                                cloudflare::update_record(dns_config, &actual_ip).await?
                            }
                            _ => {
                                return Err(
                                    "dns entry must set exactly one of aws or cloudflare".into()
                                )
                            }
                        }
                    }
                }
                Ok::<(), Box<dyn Error>>(())
            }
            .await
            {
                Ok(_) => {}
                Err(e) => {
                    error!(
                        "Error processing {}: {}",
                        dns_config.domain,
                        format_error_chain(e.as_ref())
                    );
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(config.general.poll_interval));
    }
}
