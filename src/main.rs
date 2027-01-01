plugin_toolkit::instrument::bootstrap!();
use plugin_toolkit::plugin::PluginServer;

fn main() -> plugin_toolkit::anyhow::Result<()> {
    PluginServer::named("komga", plugin_toolkit::plugin_version!())
        .service(komga::KomgaBackend::new("komga"))
        .media(komga::media::KomgaMedia)
        .instance_config::<komga::instance::KomgaInstance>()
        .serve()
}
