//! The `[pricing]` section: defaults, explicit values, manual prices and
//! the validation that guards them.

mod common;

use common::{BASE, env};
use letopis_config::{DEFAULT_LITELLM_URL, load_str};

/// 1. Without a `[pricing]` section the defaults apply:
///    the daily LiteLLM download is on, the URL is the public list, no manual prices.
#[test]
fn defaults_without_a_pricing_section() {
    let config = load_str(BASE, &env()).unwrap();
    assert!(config.pricing.litellm);
    assert_eq!(config.pricing.litellm_url, DEFAULT_LITELLM_URL);
    assert!(config.pricing.manual.is_empty());
}

/// 2. An explicit `[pricing]` section is read, key by key: the opt-out, a custom URL
///    and manual prices.
#[test]
fn an_explicit_pricing_section_is_read() {
    let toml_text = format!(
        "{BASE}\n[pricing]\nlitellm = false\nlitellm_url = \"https://example.com/prices.json\"\n\
         \n[pricing.manual]\n\"qwen/m\" = {{ input_per_mtok = 2.5, output_per_mtok = 10.0 }}\n"
    );
    let config = load_str(&toml_text, &env()).unwrap();
    assert!(!config.pricing.litellm);
    assert_eq!(
        config.pricing.litellm_url,
        "https://example.com/prices.json"
    );
    let price = config
        .pricing
        .manual
        .get("qwen/m")
        .expect("the manual price");
    assert!((price.input_per_mtok - 2.5).abs() < 1e-9);
    assert!((price.output_per_mtok - 10.0).abs() < 1e-9);
}

/// 3. A manual key without the `<provider>/<model>` shape is refused, naming the key.
#[test]
fn a_manual_key_without_provider_is_refused() {
    let toml_text = format!(
        "{BASE}\n[pricing.manual]\n\"just-a-model\" = {{ input_per_mtok = 1.0, output_per_mtok = 1.0 }}\n"
    );
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("pricing.manual.just-a-model"), "{message}");
}

/// 4. A negative price is refused.
#[test]
fn a_negative_manual_price_is_refused() {
    let toml_text = format!(
        "{BASE}\n[pricing.manual]\n\"qwen/m\" = {{ input_per_mtok = -1.0, output_per_mtok = 1.0 }}\n"
    );
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("pricing.manual.qwen/m.input_per_mtok"),
        "{message}"
    );
}

/// 5. A price list URL that is not http(s) is refused.
#[test]
fn a_non_http_price_list_url_is_refused() {
    let toml_text = format!("{BASE}\n[pricing]\nlitellm_url = \"ftp://example.com/prices.json\"\n");
    let err = load_str(&toml_text, &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("pricing.litellm_url"), "{message}");
}
