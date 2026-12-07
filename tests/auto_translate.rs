use laravel::config::Env;
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_rust_auto_translate::{AutoTranslateServiceProvider, Error, translate, translate_all};
use serde_json::{Value, json};

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "memory")]))
        .with_providers(|providers| {
            providers.add(AutoTranslateServiceProvider);
        })
        .create()
}

fn ok(text: &str) -> Value {
    json!({ "responseData": { "translatedText": text }, "responseStatus": 200, "responseDetails": "" })
}

#[tokio::test]
async fn translates_keeps_protected_terms_and_caches() {
    app()
        .scope(async || {
            let http = client::fake().with("*", ok("Use T0X com T1X"));
            let text = translate("Use Filament with `npm run dev`", "en", "pt_BR")
                .await
                .unwrap();
            assert_eq!(text, "Use Filament com `npm run dev`");
            translate("Use Filament with `npm run dev`", "en", "pt_BR")
                .await
                .unwrap();

            let sent = http.sent();
            assert_eq!(sent.len(), 1, "the second call is cached");
            let url = sent[0].url().to_string();
            assert!(url.contains("langpair=en%7Cpt-BR"), "{url}");
            assert!(url.contains("T0X"), "{url}");
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn stops_at_the_quota_and_reports_failures() {
    app()
        .scope(async || {
            let _http = client::fake()
                .with("*langpair=en%7Cfr*", json!({ "responseData": { "translatedText": "" }, "responseStatus": 403, "responseDetails": "INVALID LANGUAGE PAIR" }))
                .with("*langpair=en%7Ces*", ok("Hola"))
                .with("*", ok("MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY. NEXT AVAILABLE IN 01 HOURS 00 MINUTES 05 SECONDS"));

            assert!(matches!(
                translate("Hi", "en", "de").await,
                Err(Error::Quota { retry_after: 3605, .. })
            ));

            let result = translate_all("Hello", "en", &["es", "fr", "de", "it"]).await;
            assert_eq!(result.translated["es"], "Hola");
            assert!(result.failed["fr"].contains("INVALID LANGUAGE PAIR"));
            assert_eq!(result.retry_after, Some(3605));
            assert!(!result.translated.contains_key("it"), "not tried after the quota");
            assert!(!result.is_complete());

            assert!(translate_all("  ", "en", &["es"]).await.translated.is_empty());
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}
