use crate::cli_args;
use log::{error, info};
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::sync::OnceLock;
use validator::{Validate, ValidationErrors, ValidationErrorsKind};

#[derive(Debug, Default, Deserialize, Validate)]
pub struct GeneralConfig {
    #[validate(range(min = 1, message = "general.poll_interval must be greater than 0"))]
    pub poll_interval: u64,
    /// Console-local key from UniFi Network → Integrations. Absent or blank uses UPnP.
    #[serde(default, deserialize_with = "empty_string_as_none")]
    pub unifi_api_key: Option<String>,
    /// SHA-256 of the console certificate. Required before the API key is sent.
    #[serde(default, deserialize_with = "empty_string_as_none")]
    pub unifi_cert_sha256: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
pub struct AwsConfig {
    #[validate(length(min = 1, message = "access_key is required"))]
    pub access_key: String,
    #[validate(length(min = 1, message = "secret_key is required"))]
    pub secret_key: String,
    #[validate(length(min = 1, message = "hosted_zone_id is required"))]
    pub hosted_zone_id: String,
    #[validate(length(min = 1, message = "record_name is required"))]
    pub record_name: String,
    #[validate(range(min = 1, message = "ttl must be greater than 0"))]
    pub record_ttl: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
pub struct CloudflareConfig {
    #[validate(length(min = 1, message = "api_token is required"))]
    pub api_token: String,
    #[validate(length(min = 1, message = "zone_id is required"))]
    pub zone_id: String,
    #[validate(length(min = 1, message = "record_name is required"))]
    pub record_name: String,
    #[validate(range(min = 1, message = "ttl must be greater than 0"))]
    pub record_ttl: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, Validate)]
pub struct DnsConfig {
    #[validate(length(min = 1, message = "domain is required"))]
    pub domain: String,
    #[validate(nested)]
    pub aws: Option<AwsConfig>,
    #[validate(nested)]
    pub cloudflare: Option<CloudflareConfig>,
}

#[derive(Debug, Default, Deserialize, Validate)]
pub struct Config {
    #[validate(nested)]
    pub general: GeneralConfig,
    #[validate(nested)]
    #[validate(length(min = 1, message = "At least one DNS configuration is required"))]
    pub dns: Vec<DnsConfig>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

fn welcome_msg() -> String {
    format!(
        "\n========================================\n     🌐  Welcome to IpSync v{}!  🖧    \n========================================\n",
        env!("CARGO_PKG_VERSION")
    )
}

pub static DEFAULT_CONFIG: &'static str = r#"
[general]
poll_interval = 60
# Optional. Console-local key from UniFi Network → Integrations.
# When set, the WAN address comes only from the console.
# SHA-256 of the console certificate. The API key is sent only when
# the certificate presented by 192.168.1.1 matches this value.
unifi_api_key = ""
unifi_cert_sha256 = ""

[[dns]]
domain = "test.example.com"

[dns.aws]
access_key = "your_access_key"
secret_key = "your_secret_key"
hosted_zone_id = "your_zone_id"
record_name = "your_a_record_name"
record_ttl = 60

[[dns]]
domain = "home.example.com"

[dns.cloudflare]
api_token = "your_api_token"
zone_id = "your_zone_id"
record_name = "home.example.com"
record_ttl = 60
"#;

pub static MISSING_CONFIG: &'static str = r#"
Error: Configuration file not found.

To proceed, you have the following options:
1. Create a configuration file at the default location: `/etc/ipsync.conf`*.
2. Specify a custom configuration path using the `-c` flag:
   Example: `ipsync -c /your/custom/path.conf`.

*You can generate a default configuration:
Run `ipsync -g > /etc/ipsync.conf` to create one from a model.
**Important**: After generating the file, open it and edit the settings to match your environment (e.g., domain, AWS credentials, etc.).
"#;

fn empty_string_as_none<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.filter(|s| !s.trim().is_empty()))
}

fn report_validation_errors(errors: &ValidationErrors) {
    for (_, kind) in errors.errors() {
        match kind {
            ValidationErrorsKind::Struct(nested) => report_validation_errors(nested),
            ValidationErrorsKind::List(list) => {
                for nested in list.values() {
                    report_validation_errors(nested);
                }
            }
            ValidationErrorsKind::Field(field_errors) => {
                for err in field_errors {
                    if let Some(msg) = &err.message {
                        error!("Incorrect configuration: {}", msg);
                    }
                }
            }
        }
    }
}

fn load_config() -> Config {
    let config_path = cli_args::get_args().get_one::<String>("config");

    let config_content: String = fs::read_to_string(
        config_path.unwrap_or(&"/etc/ipsync.conf".to_string()),
    )
    .unwrap_or_else(|_| {
        error!("{MISSING_CONFIG}");
        std::process::exit(1)
    });

    let cfg = toml::de::from_str::<Config>(&config_content).unwrap_or_else(|e| {
        error!("Unable to parse general config file: {} ", e.message());
        std::process::exit(1)
    });

    if let Err(errors) = cfg.validate() {
        report_validation_errors(&errors);
        std::process::exit(1);
    }

    for (i, dns_cfg) in cfg.dns.iter().enumerate() {
        match (&dns_cfg.aws, &dns_cfg.cloudflare) {
            (Some(_), None) | (None, Some(_)) => {}
            _ => {
                error!(
                    "Incorrect configuration: dns[{}] ({}) must set exactly one of aws or cloudflare",
                    i, dns_cfg.domain
                );
                std::process::exit(1);
            }
        }
    }

    info!("{}", welcome_msg());
    info!(
        "Config loaded: {} DNS configuration(s), {}s polling, UniFi API key {}",
        cfg.dns.len(),
        cfg.general.poll_interval,
        if cfg.general.unifi_api_key.is_some() {
            "configured"
        } else {
            "not set"
        }
    );
    for dns_cfg in &cfg.dns {
        match (&dns_cfg.aws, &dns_cfg.cloudflare) {
            (Some(aws), None) => info!(
                "  - Domain: {}, Route 53 hosted zone: {}",
                dns_cfg.domain, aws.hosted_zone_id
            ),
            (None, Some(cloudflare)) => info!(
                "  - Domain: {}, Cloudflare zone: {}",
                dns_cfg.domain, cloudflare.zone_id
            ),
            _ => {}
        }
    }
    return cfg;
}

pub fn get_config() -> &'static Config {
    &CONFIG.get_or_init(load_config)
}
