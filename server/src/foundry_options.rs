//! Reverse-proxy settings for Foundry.
//!
//! Foundry has no command-line flags for `hostname`, `proxySSL` or `proxyPort`
//! and ignores them without a warning: they are only read from
//! `Config/options.json`. Since 14.371 it also refuses websockets whose Origin
//! doesn't match those settings, which breaks the UI behind a TLS proxy.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use tracing::{info, warn};

const DEFAULT_PROXY_PORT: u16 = 443;
/// The image's default `APPLICATION_HOST`: a stand-in, never a real hostname.
const PLACEHOLDER_HOST: &str = "foundry.vtt";

#[derive(Debug, Clone, PartialEq)]
pub struct ProxySettings {
    /// `None` when `APPLICATION_HOST` was never set to a real hostname.
    pub hostname: Option<String>,
    pub port: u16,
}

impl ProxySettings {
    /// The settings to apply, or `None` unless `SSL_PROXY` is on.
    pub fn from_env() -> Option<Self> {
        Self::parse(
            env::var("SSL_PROXY").ok().as_deref(),
            env::var("APPLICATION_HOST").ok().as_deref(),
            env::var("PROXY_PORT").ok().as_deref(),
        )
    }

    fn parse(ssl_proxy: Option<&str>, host: Option<&str>, port: Option<&str>) -> Option<Self> {
        let enabled = matches!(
            ssl_proxy.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
            Some("true" | "1" | "yes")
        );
        enabled.then(|| Self {
            hostname: host
                .map(str::trim)
                .filter(|h| !h.is_empty() && *h != PLACEHOLDER_HOST)
                .map(str::to_string),
            port: port
                .and_then(|p| p.trim().parse().ok())
                .unwrap_or(DEFAULT_PROXY_PORT),
        })
    }

    /// Turns `proxySSL` on and fills in the hostname and port if they are unset,
    /// so values an admin chose survive. Returns whether anything changed.
    fn apply(&self, options: &mut Map<String, Value>) -> bool {
        let before = options.clone();
        options.insert("proxySSL".into(), json!(true));
        for (key, value) in [
            ("hostname", json!(self.hostname)),
            ("proxyPort", json!(self.port)),
        ] {
            if options.get(key).is_none_or(Value::is_null) {
                options.insert(key.into(), value);
            }
        }
        *options != before
    }

    /// Applies the settings to `<data_dir>/Config/options.json`, creating it if
    /// needed (Foundry fills in the defaults for missing keys). A file that
    /// isn't a JSON object is left alone.
    fn write(&self, data_dir: &Path) -> Result<bool> {
        let config_dir = data_dir.join("Config");
        let path = config_dir.join("options.json");

        let mut options = match fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str(&contents)
                .with_context(|| format!("{} is not valid JSON", path.display()))?
            {
                Value::Object(map) => map,
                _ => bail!("{} is not a JSON object", path.display()),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => Map::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };

        if !self.apply(&mut options) {
            return Ok(false);
        }

        // Write beside the file and rename, so a crash can't truncate it.
        fs::create_dir_all(&config_dir)?;
        let tmp = config_dir.join(".options.json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&options)?)?;
        if let Ok(existing) = fs::metadata(&path) {
            fs::set_permissions(&tmp, existing.permissions())?;
        }
        fs::rename(&tmp, &path)?;
        Ok(true)
    }
}

/// Call before every launch, while Foundry isn't running. A failure is logged,
/// not fatal: Foundry can still start with the options it has.
pub fn ensure_proxy_options(data_dir: &Path) {
    let Some(settings) = ProxySettings::from_env() else {
        return;
    };
    match settings.write(data_dir) {
        Ok(true) => info!("Set the reverse-proxy options in Foundry's options.json"),
        Ok(false) => {}
        Err(e) => warn!("Could not set Foundry's reverse-proxy options: {:#}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                env::temp_dir().join(format!("foundry-options-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("Config")).unwrap();
            Self(dir)
        }
        fn options(&self) -> PathBuf {
            self.0.join("Config/options.json")
        }
        fn read(&self) -> Value {
            serde_json::from_str(&fs::read_to_string(self.options()).unwrap()).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn settings() -> ProxySettings {
        ProxySettings {
            hostname: Some("vtt.example.com".into()),
            port: 443,
        }
    }

    #[test]
    fn only_applies_when_ssl_proxy_is_on() {
        for off in [None, Some(""), Some("false"), Some("0")] {
            assert_eq!(ProxySettings::parse(off, Some("h"), None), None);
        }
        for on in ["true", "TRUE", "1", "yes"] {
            assert_eq!(
                ProxySettings::parse(Some(on), Some("vtt.example.com"), None),
                Some(settings())
            );
        }
    }

    #[test]
    fn never_saves_the_placeholder_hostname() {
        for host in [None, Some(""), Some("foundry.vtt")] {
            let settings = ProxySettings::parse(Some("true"), host, None).unwrap();
            let mut options = Map::new();
            settings.apply(&mut options);
            assert_eq!(options.get("hostname"), Some(&Value::Null));
            assert_eq!(options.get("proxySSL"), Some(&json!(true)));
        }
    }

    #[test]
    fn proxy_port_can_be_overridden_and_bad_values_fall_back() {
        let port = |p| {
            ProxySettings::parse(Some("true"), None, Some(p))
                .unwrap()
                .port
        };
        assert_eq!(port("8443"), 8443);
        assert_eq!(port("https"), 443);
    }

    #[test]
    fn fills_unset_options_and_keeps_the_rest() {
        let dir = TempDir::new("fills");
        fs::write(
            dir.options(),
            r#"{"hostname":null,"proxyPort":null,"proxySSL":false,"port":4444,"world":"example"}"#,
        )
        .unwrap();

        assert!(settings().write(&dir.0).unwrap());
        assert_eq!(
            dir.read(),
            json!({"hostname":"vtt.example.com","proxyPort":443,"proxySSL":true,"port":4444,"world":"example"})
        );
        assert!(!settings().write(&dir.0).unwrap(), "second run is a no-op");
    }

    #[test]
    fn keeps_a_hostname_and_port_the_admin_chose() {
        let dir = TempDir::new("keeps");
        let chosen = r#"{"hostname":"other.example.com","proxyPort":8443,"proxySSL":true}"#;
        fs::write(dir.options(), chosen).unwrap();

        assert!(!settings().write(&dir.0).unwrap());
        assert_eq!(fs::read_to_string(dir.options()).unwrap(), chosen);
    }

    #[test]
    fn creates_the_file_on_a_fresh_install() {
        let dir = TempDir::new("fresh");
        fs::remove_dir(dir.0.join("Config")).unwrap();

        assert!(settings().write(&dir.0).unwrap());
        assert_eq!(
            dir.read(),
            json!({"hostname":"vtt.example.com","proxyPort":443,"proxySSL":true})
        );
    }

    #[test]
    fn leaves_an_unreadable_file_alone() {
        let dir = TempDir::new("invalid");
        for bad in ["{not json", "[]"] {
            fs::write(dir.options(), bad).unwrap();
            assert!(settings().write(&dir.0).is_err());
            assert_eq!(fs::read_to_string(dir.options()).unwrap(), bad);
        }
    }
}
