#![allow(clippy::disallowed_types)]

pub mod api;
pub mod audit;
pub mod execute;
pub mod instance;
pub mod media;
pub mod operations;
pub mod parse;
pub mod readlist;
pub mod series_meta;
pub mod tools;

pub mod komga_api {
    #[allow(
        clippy::all,
        dead_code,
        unused_imports,
        unused_variables,
        non_snake_case
    )]
    mod generated {
        include!(concat!(env!("OUT_DIR"), "/komga_codegen.rs"));
    }

    pub use generated::{types, ByteStream, Error, ResponseValue};

    pub struct Client(generated::Client);

    impl Client {
        pub fn new(
            base_url: &str,
            api_key: &str,
            insecure: bool,
        ) -> plugin_toolkit::prelude::Result<Self> {
            let http = plugin_toolkit::api_client::ApiClientBuilder::new()
                .header("X-API-Key", api_key)?
                .insecure(insecure)
                .build()?;
            Ok(Self(generated::Client::new_with_client(
                base_url.trim_end_matches('/'),
                http,
            )))
        }
    }

    impl std::ops::Deref for Client {
        type Target = generated::Client;
        fn deref(&self) -> &generated::Client {
            &self.0
        }
    }
}

use plugin_toolkit::service::{
    BoxFuture, Routes, Runtime, ServiceBackend, ServiceCapability, ServiceError, ServiceStatus,
    WorkloadSpec,
};

#[derive(Debug, Clone)]
pub struct KomgaBackend {
    provider: &'static str,
}

impl KomgaBackend {
    pub fn new(provider: &'static str) -> Self {
        Self { provider }
    }
}

impl ServiceBackend for KomgaBackend {
    fn provider(&self) -> &str {
        self.provider
    }

    fn runtimes(&self) -> Vec<Runtime> {
        vec![Runtime::Docker, Runtime::Podman, Runtime::Lxc, Runtime::Vm]
    }

    fn capabilities(&self) -> Vec<ServiceCapability> {
        vec![
            ServiceCapability::Deploy,
            ServiceCapability::Backup,
            ServiceCapability::Restore,
            ServiceCapability::Configure,
            ServiceCapability::Status,
        ]
    }

    fn default_port(&self) -> u16 {
        25600
    }

    fn data_paths(&self) -> Vec<String> {
        vec!["/config".to_string()]
    }

    fn workload_spec<'a>(
        &'a self,
        _runtime: Runtime,
        _instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<WorkloadSpec, ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("komga.workload_spec")) })
    }

    fn configure<'a>(
        &'a self,
        _instance: &'a str,
        _routes: &'a Routes,
        _config: &'a str,
    ) -> BoxFuture<'a, Result<(), ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("komga.configure")) })
    }

    fn status<'a>(
        &'a self,
        _instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<ServiceStatus, ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("komga.status")) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_provider() {
        let b = KomgaBackend::new("komga");
        assert_eq!(b.provider(), "komga");
    }
}
