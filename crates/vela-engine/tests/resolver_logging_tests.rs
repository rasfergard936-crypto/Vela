mod common;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::span;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::resolver::resolve_media_url_with_profile;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use common::range_cdn::{start_range_cdn, RangeCdnConfig};

struct EventRecorder {
    lines: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
struct LineVisitor {
    parts: Vec<String>,
}

impl Visit for LineVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.parts.push(format!("{}={:?}", field.name(), value));
    }
}

impl Subscriber for EventRecorder {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.target().starts_with("vela_")
    }
    fn register_callsite(&self, _meta: &'static Metadata<'static>) -> Interest {
        Interest::always()
    }
    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}
    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut visitor = LineVisitor::default();
        event.record(&mut visitor);
        let line = format!(
            "{} {} {}",
            event.metadata().level(),
            event.metadata().target(),
            visitor.parts.join(" ")
        );
        if let Ok(mut guard) = self.lines.lock() {
            guard.push(line);
        }
    }
    fn enter(&self, _span: &span::Id) {}
    fn exit(&self, _span: &span::Id) {}
}

#[test]
fn resolver_logs_completion_and_failure_with_elapsed_ms() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let subscriber = EventRecorder {
        lines: Arc::clone(&lines),
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    tracing::subscriber::with_default(subscriber, || {
        rt.block_on(async {
            let tools = ToolPaths::default_local_appdata().expect("tools");
            let job = ProcessJob::new().expect("job");

            let direct_url = SafeHttpUrl::parse("https://cdn.example.com/movie.mp4").unwrap();
            let resolved = resolve_media_url_with_profile(
                &direct_url,
                &tools,
                &job,
                HttpClientConfig::default(),
                FormatProfile::Mp4Universal,
            )
            .await
            .expect("direct resolve");
            assert_eq!(resolved.title, "movie");

            let cdn = start_range_cdn(RangeCdnConfig {
                routes: HashMap::new(),
                rate_limit_every_n: None,
            })
            .await
            .expect("cdn");
            let missing_hls =
                SafeHttpUrl::parse(&format!("{}/missing/master.m3u8", cdn.base_url())).unwrap();
            let http_cfg = HttpClientConfig {
                extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
                ..HttpClientConfig::default()
            };
            let err = resolve_media_url_with_profile(
                &missing_hls,
                &tools,
                &job,
                http_cfg,
                FormatProfile::Mp4Universal,
            )
            .await
            .expect_err("expected 404");
            assert!(err.to_string().contains("404"));
        });
    });

    let captured = lines.lock().expect("lock lines").join("\n");
    assert!(
        captured.contains("resolving media URL"),
        "missing start log: {captured}"
    );
    assert!(
        captured.contains("URL resolved")
            && captured.contains("elapsed_ms=")
            && captured.contains("route=\"native_direct\"")
            && captured.contains("engine=native_direct"),
        "missing URL resolved log with elapsed_ms: {captured}"
    );
    assert!(
        captured.contains("URL resolve failed")
            && captured.contains("elapsed_ms=")
            && captured.contains("route=\"native_hls\""),
        "missing URL resolve failed log with elapsed_ms: {captured}"
    );
}
