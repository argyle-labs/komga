use plugin_toolkit::anyhow::{anyhow, Result};
use plugin_toolkit::contract::config::OrcaEnv;
use plugin_toolkit::instances::{instances, InstanceConfig, PluginInstance};
use plugin_toolkit::secrets::get_required;
use plugin_toolkit::tool_manifest::minimal_ctx;
use serde::Deserialize;

use crate::api::Komga;

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct KomgaInstance {
    pub base_url: String,
    #[serde(default)]
    pub insecure: bool,
}

impl InstanceConfig for KomgaInstance {
    const PLUGIN: &'static str = "komga";
}

fn first_enabled() -> Result<Option<PluginInstance<KomgaInstance>>> {
    let mut ctx = minimal_ctx(OrcaEnv::default());
    ctx.set_plugin_principal(KomgaInstance::PLUGIN);
    Ok(instances::<KomgaInstance>(&ctx)?
        .into_iter()
        .filter(|i| i.enabled)
        .min_by(|a, b| a.name.cmp(&b.name)))
}

fn connect_to(instance: &PluginInstance<KomgaInstance>) -> Result<Komga> {
    let decl = instance
        .secrets
        .get("api_key")
        .ok_or_else(|| anyhow!("instance `{}` has no `api_key` secret", instance.name))?;
    let api_key = get_required(&decl.path.to_string())?;
    Komga::new(
        &instance.config.base_url,
        api_key.expose_secret(),
        instance.config.insecure,
    )
}

pub fn connect() -> Result<Option<Komga>> {
    first_enabled()?.as_ref().map(connect_to).transpose()
}
