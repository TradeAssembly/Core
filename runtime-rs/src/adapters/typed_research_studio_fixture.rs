// Explicit test-only Studio wire fixture. Never linked into a customer binary.
use crate::service::TradeAssemblyService;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

pub(super) struct Settings {
    stage: PathBuf,
    issuer: String,
    credential: String,
    port: u16,
    pub(super) resume: bool,
}
impl Settings {
    pub(super) fn from_env() -> Option<Self> {
        let stage = std::env::var_os("F2_STUDIO_TYPED_WIRE_STAGE")?;
        let stage = fs::canonicalize(stage).expect("existing disposable wire stage");
        let issuer = std::env::var("F2_STUDIO_TYPED_WIRE_ISSUER").expect("test issuer");
        let url = url::Url::parse(&issuer).expect("test issuer URL");
        assert_eq!(url.scheme(), "http");
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let credential =
            std::env::var("F2_STUDIO_TYPED_WIRE_KEY").expect("test transport credential");
        assert!(credential.len() >= 32);
        let port = std::env::var("F2_STUDIO_TYPED_WIRE_CORE_PORT")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(port, 0);
        Some(Self {
            stage,
            issuer,
            credential,
            port,
            resume: std::env::var("F2_STUDIO_TYPED_WIRE_RESUME").as_deref() == Ok("1"),
        })
    }
    pub(super) fn owner(&self) -> (String, String) {
        (
            self.issuer.clone(),
            crate::adapters::studio_identity::stable_actor(&self.issuer, "tradeassembly-e2e-user"),
        )
    }
    pub(super) fn configure(&self, service: &TradeAssemblyService) -> TradeAssemblyService {
        let mut runtime = (*service.runtime()).clone();
        runtime.identity = Arc::new(
            crate::adapters::local::system::LocalOidcIdentity::with_trusted_studio_credential(
                service.db(),
                &self.issuer,
                "tradeassembly-e2e",
                Some(self.credential.clone()),
            )
            .unwrap(),
        );
        TradeAssemblyService::from_runtime(service.db(), runtime)
    }
    pub(super) fn resume_server(&self) {
        let ready: Value =
            serde_json::from_slice(&fs::read(self.stage.join("core-ready.json")).unwrap()).unwrap();
        let root = fs::canonicalize(ready["fixtureRoot"].as_str().unwrap()).unwrap();
        let db = fs::canonicalize(ready["dbPath"].as_str().unwrap()).unwrap();
        assert_eq!(db.parent(), Some(root.as_path()));
        assert_eq!(db.file_name().unwrap(), "service.db");
        let mut runtime = crate::adapters::local::test_runtime(db.to_str().unwrap());
        runtime.plugin_packages = Arc::new(
            crate::adapters::plugin_packages::LocalPluginPackageStore::new(
                root.join("package-store"),
            )
            .unwrap(),
        );
        let service = self.configure(&TradeAssemblyService::from_runtime(
            db.to_str().unwrap(),
            runtime,
        ));
        self.serve(&service, ready);
    }
    pub(super) fn serve(&self, service: &TradeAssemblyService, mut ready: Value) {
        assert!(ready["runId"].as_str().is_some());
        assert!(ready["secondRunId"].as_str().is_some());
        let service = self.configure(service);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", self.port))
                .await
                .unwrap();
            ready["pid"] = json!(std::process::id());
            ready["origin"] = json!(format!("http://127.0.0.1:{}", self.port));
            let name = if self.resume {
                "core-restarted.json"
            } else {
                "core-ready.json"
            };
            let pending = self.stage.join(format!("{name}.pending"));
            fs::write(&pending, serde_json::to_vec(&ready).unwrap()).unwrap();
            fs::rename(pending, self.stage.join(name)).unwrap();
            let stop = self.stage.join("stop-core");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
            axum::serve(listener, crate::http::build_router(service))
                .with_graceful_shutdown(async move {
                    while !stop.exists() {
                        assert!(
                            tokio::time::Instant::now() < deadline,
                            "Studio wire fixture deadline exceeded"
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await
                .unwrap();
        });
    }
}
