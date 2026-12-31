use super::*;

pub(super) fn parse_cli_flags(argv: &[&str]) -> Result<ConfigLayer, IneligibleReason> {
    parse_cli_flags_in(&mut FirstReason, &mut CliArgv::plain(argv), true, None)
}

pub(super) fn flatten_config(
    config: &NpmConfig,
    cli: &ConfigLayer,
    cmd: InstallCommand,
) -> Result<EffectiveConfig, IneligibleReason> {
    flatten_config_in(&mut FirstReason, config, cli, cmd, false)
}

impl IniDecoded {
    pub(super) fn keys(&self) -> Vec<&str> {
        self.top.iter().map(|(k, _)| k.as_str()).collect()
    }
}

pub(super) fn test_platform() -> Platform {
    Platform::new("darwin", "arm64", None::<String>)
}
