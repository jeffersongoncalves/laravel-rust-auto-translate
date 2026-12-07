![Laravel Rust Auto Translate](banners/laravel-rust-auto-translate.png)

# Laravel Rust Auto Translate

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-auto-translate?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-auto-translate/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-auto-translate/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-auto-translate/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-auto-translate?style=flat-square)](LICENSE.md)

Machine translation for [Laravel for Rust](https://laravel.com/rust) through [MyMemory](https://mymemory.translated.net/) (free, no key):

- **Protected text stays verbatim:** `code`, vendor/package ids, CamelCase identifiers and a list of names (Laravel, Filament, Livewire...) are swapped for placeholders MyMemory keeps.
- **Long text** is sent sentence by sentence (MyMemory takes at most 500 bytes a request).
- **Quota errors**, which MyMemory sends as HTTP 200 with the warning as the "translation", become `Error::Quota` with the seconds until the reset: the warning is never returned as a translation.
- **Cached** by text and locale pair (30 days), so the same text never spends the quota twice.

Rust port of [jeffersongoncalves/laravel-auto-translate](https://github.com/jeffersongoncalves/laravel-auto-translate).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
laravel-rust-auto-translate = { git = "https://github.com/jeffersongoncalves/laravel-rust-auto-translate" }
```

```rust
providers.add(laravel_rust_auto_translate::AutoTranslateServiceProvider);
```

| Env | Default | |
|---|---|---|
| `MYMEMORY_EMAIL` | unset | Contact email: raises the free quota from ~5k to ~50k characters a day |
| `AUTO_TRANSLATE_CACHE` | `true` | Cache translations |
| `AUTO_TRANSLATE_CACHE_STORE` | default store | Cache store |

Protected terms, the cache TTL, the timeout and the locale map (`pt` and `pt_BR` → `pt-BR`; MyMemory reads `pt` as pt-PT) live in `AutoTranslateConfig`; change them with `config.section_mut::<AutoTranslateConfig>()`.

## Usage

```rust
use laravel_rust_auto_translate::{Error, translate, translate_all};

let text = translate("Install it with `composer require`", "en", "pt_BR").await?;

// Several locales: stops at the first quota error, keeps going past other failures.
let result = translate_all(&post.body, "en", &["pt_BR", "es", "fr"]).await;
result.translated;     // {"es": "..", "pt_BR": ".."}
result.failed;         // {"fr": "MyMemory translation failed: .."}
result.retry_after;    // Some(seconds) when the quota ran out: retry the rest later
result.is_complete();

match translate(text, "en", "de").await {
    Err(Error::Quota { retry_after, .. }) => { /* dispatch again in retry_after seconds */ }
    other => { /* .. */ }
}
```

## Errors

`translate` returns `Result<String, Error>`: `Quota { message, retry_after }`, `Failed(details)` (MyMemory answered without a translation), `Http(..)` and `Cache(..)`. The PHP package's `TranslateAttributeJob` builds on spatie/laravel-translatable and isn't ported: call `translate_all` from your own job and store the results where your model keeps translations.

## Testing

```bash
cargo test
```

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
