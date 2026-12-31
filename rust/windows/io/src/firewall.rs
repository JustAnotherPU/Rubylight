//! Windows Firewall rules that keep Moonlight from reaching the host. The
//! installer allows the host on every network, but a block rule (left when
//! Windows' "allow access" prompt was dismissed, for instance on a network
//! marked public) overrides any allow rule, and restoring the firewall's
//! defaults removes the installer's. [`allow`] puts both right when asked.

use anyhow::{Context, Result, ensure};
use std::path::Path;
use windows::{
    Win32::{
        Foundation::{VARIANT_FALSE, VARIANT_TRUE},
        NetworkManagement::WindowsFirewall::*,
        System::{Com::*, Ole::IEnumVARIANT, Variant::*},
    },
    core::{BSTR, Interface},
};

/// What [`problems`] says where no rule helps. It names its own remedy.
pub const BLOCKS_ALL: &str = "Windows Firewall blocks all incoming connections on this network. Turn that off in Windows Security > Firewall & network protection, for the network marked active";
/// The name setup gives its rule, so that uninstalling removes this one too.
const RULE: &str = "Rubylight";

struct ComUninit(bool);
impl Drop for ComUninit {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs with CoInitializeEx returning S_OK or S_FALSE on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn expand_env_path(text: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    if !text.contains('%') {
        return text.to_owned();
    }
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated; two-call buffer sizing reads only into `out`.
    unsafe {
        let len = ExpandEnvironmentStringsW(windows::core::PCWSTR(wide.as_ptr()), None);
        if len == 0 {
            return text.to_owned();
        }
        let mut out = vec![0u16; len as usize];
        let written =
            ExpandEnvironmentStringsW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut out));
        if written == 0 || written as usize > out.len() {
            return text.to_owned();
        }
        String::from_utf16_lossy(&out[..written.saturating_sub(1) as usize])
    }
}

fn wildcard_field(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || trimmed == "*"
}

/// Whether a rule for `app_name` is for this program and no other.
fn names(app_name: Option<&str>, program_lower: &str) -> bool {
    app_name.is_some_and(|name| expand_env_path(name.trim()).to_lowercase() == program_lower)
}

fn rule_applies(
    app_name: Option<&str>,
    local_ports: Option<&str>,
    remote_addresses: Option<&str>,
    action: NET_FW_ACTION,
    program_lower: &str,
) -> bool {
    // Empty ApplicationName matches all programs.
    let every_program = app_name.is_none_or(|name| name.trim().is_empty());
    if !every_program && !names(app_name, program_lower) {
        return false;
    }
    let any_port = local_ports.is_none_or(wildcard_field);
    let any_remote = remote_addresses.is_none_or(wildcard_field);
    match action {
        NET_FW_ACTION_BLOCK => {
            // Broad block-all or any block targeting the host executable overrides allow rules.
            !every_program || (any_port && any_remote)
        }
        NET_FW_ACTION_ALLOW => {
            // A generic wildcard allow without ports/remotes counts only when unrestricted;
            // program-scoped allow rules still require unrestricted ports/remotes or all.
            any_port && any_remote
        }
        _ => false,
    }
}

fn protocol_mask(protocol: i32) -> (bool, bool) {
    if protocol == NET_FW_IP_PROTOCOL_ANY.0 {
        (true, true)
    } else if protocol == NET_FW_IP_PROTOCOL_TCP.0 {
        (true, false)
    } else if protocol == NET_FW_IP_PROTOCOL_UDP.0 {
        (false, true)
    } else {
        (false, false)
    }
}

struct RuleSummary<'a> {
    name: &'a str,
    direction: NET_FW_RULE_DIRECTION,
    enabled: bool,
    profiles: i32,
    action: NET_FW_ACTION,
    protocol: i32,
    app_name: Option<&'a str>,
    local_ports: Option<&'a str>,
    remote_addresses: Option<&'a str>,
}

struct FirewallTracker {
    enabled_profiles: i32,
    blocking_profiles: i32,
    block_all_profiles: i32,
    allowed_tcp: i32,
    allowed_udp: i32,
    problems: Vec<String>,
}

impl FirewallTracker {
    fn new(enabled_profiles: i32, blocking_profiles: i32, block_all_profiles: i32) -> Self {
        Self {
            enabled_profiles,
            blocking_profiles,
            block_all_profiles,
            allowed_tcp: 0,
            allowed_udp: 0,
            problems: Vec::new(),
        }
    }

    fn record(&mut self, rule: RuleSummary<'_>, program_lower: &str) {
        let matched_profiles = rule.profiles & self.enabled_profiles;
        if rule.direction != NET_FW_RULE_DIR_IN || !rule.enabled || matched_profiles == 0 {
            return;
        }
        let (covers_tcp, covers_udp) = protocol_mask(rule.protocol);
        if !covers_tcp && !covers_udp {
            return;
        }
        if !rule_applies(
            rule.app_name,
            rule.local_ports,
            rule.remote_addresses,
            rule.action,
            program_lower,
        ) {
            return;
        }
        match rule.action {
            NET_FW_ACTION_BLOCK => self.problems.push(format!(
                "Windows Firewall rule \"{}\" blocks incoming connections to the host",
                rule.name
            )),
            NET_FW_ACTION_ALLOW => {
                let allowable = matched_profiles & !self.block_all_profiles;
                if covers_tcp {
                    self.allowed_tcp |= allowable;
                }
                if covers_udp {
                    self.allowed_udp |= allowable;
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.block_all_profiles != 0 {
            return vec![BLOCKS_ALL.into()];
        }
        let missing_allow = (self.allowed_tcp & self.blocking_profiles) != self.blocking_profiles
            || (self.allowed_udp & self.blocking_profiles) != self.blocking_profiles;
        if missing_allow && self.problems.is_empty() {
            self.problems.push(
                "No Windows Firewall rule allows incoming connections to the host on this network"
                    .into(),
            );
        }
        self.problems
    }
}

/// Extracts an [`INetFwRule`] only when `variant` carries a `VT_DISPATCH` object.
///
/// # Safety
/// `variant` must be an initialized Win32 `VARIANT`.
unsafe fn variant_rule(variant: &VARIANT) -> Option<INetFwRule> {
    // SAFETY: Reading the tag `vt` on a valid `VARIANT` is always safe; `pdispVal` is read only
    // when `vt == VT_DISPATCH`.
    unsafe {
        if variant.Anonymous.Anonymous.vt != VT_DISPATCH {
            return None;
        }
        variant
            .Anonymous
            .Anonymous
            .Anonymous
            .pdispVal
            .as_ref()
            .and_then(|dispatch| dispatch.cast::<INetFwRule>().ok())
    }
}

/// Windows Firewall's settings, with COM on this thread for as long as they are in use.
struct Policy {
    policy: INetFwPolicy2,
    // Last, so that COM goes after the policy.
    _com: ComUninit,
}

impl Policy {
    fn open() -> Result<Self> {
        // SAFETY: COM is initialised on this thread (and uninitialised strictly when CoInitializeEx
        // returned S_OK or S_FALSE) before the policy is created, and outlives it.
        unsafe {
            let init = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com = ComUninit(
                init == windows::Win32::Foundation::S_OK
                    || init == windows::Win32::Foundation::S_FALSE,
            );
            let policy = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
            Ok(Self { policy, _com })
        }
    }

    fn each_rule(&self, mut visit: impl FnMut(&INetFwRule) -> Result<()>) -> Result<()> {
        // SAFETY: COM is initialised for as long as `self` lives, and each enumerated VARIANT is
        // tag-checked before VariantClear.
        unsafe {
            let items: IEnumVARIANT = self.policy.Rules()?._NewEnum()?.cast()?;
            loop {
                let mut item = [VARIANT::default()];
                let mut fetched = 0;
                if items.Next(&mut item, &mut fetched).is_err() || fetched == 0 {
                    return Ok(());
                }
                let rule = variant_rule(&item[0]);
                let _ = VariantClear(&mut item[0]);
                if let Some(rule) = rule {
                    visit(&rule)?;
                }
            }
        }
    }

    /// Switches off the inbound block rules for `program` and no other program.
    fn unblock(&self, program: &Path) -> Result<()> {
        let program = lower(program);
        self.each_rule(|rule| {
            // SAFETY: COM is initialised for as long as `self` lives, and with it the rule.
            unsafe {
                let app_name = rule.ApplicationName().ok().map(|b| b.to_string());
                if names(app_name.as_deref(), &program)
                    && rule.Direction() == Ok(NET_FW_RULE_DIR_IN)
                    && rule.Action() == Ok(NET_FW_ACTION_BLOCK)
                    && rule.Enabled().is_ok_and(|enabled| enabled.as_bool())
                {
                    rule.SetEnabled(VARIANT_FALSE)?;
                }
            }
            Ok(())
        })
    }

    /// Adds an inbound rule for `program` on every network.
    fn add(&self, name: &str, program: &Path, action: NET_FW_ACTION) -> Result<()> {
        // SAFETY: COM is initialised for as long as `self` lives; the rule is complete before
        // Windows gets it.
        unsafe {
            let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            rule.SetName(&BSTR::from(name))?;
            rule.SetApplicationName(&BSTR::from(program.to_string_lossy().as_ref()))?;
            rule.SetDirection(NET_FW_RULE_DIR_IN)?;
            rule.SetAction(action)?;
            rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
            rule.SetEnabled(VARIANT_TRUE)?;
            self.policy.Rules()?.Add(&rule)?;
        }
        Ok(())
    }
}

fn lower(program: &Path) -> String {
    program.to_string_lossy().to_lowercase()
}

/// What Windows Firewall does to inbound traffic for `program` on the networks
/// the PC is on now: each enabled block rule naming it, or the absence of any
/// allow rule. Empty when nothing stands in the way or the firewall is off. Rules
/// name the program, so the port doesn't matter here.
pub fn problems(program: &Path, _base_port: u16) -> Result<Vec<String>> {
    let firewall = Policy::open()?;
    let mut enabled_profiles = 0i32;
    let mut blocking_profiles = 0i32;
    let mut block_all_profiles = 0i32;
    // SAFETY: COM is initialised for as long as `firewall` lives.
    unsafe {
        let policy = &firewall.policy;
        let active = policy.CurrentProfileTypes()?;
        for profile in [
            NET_FW_PROFILE2_DOMAIN,
            NET_FW_PROFILE2_PRIVATE,
            NET_FW_PROFILE2_PUBLIC,
        ] {
            if active & profile.0 != 0 && policy.get_FirewallEnabled(profile)?.as_bool() {
                enabled_profiles |= profile.0;
                if policy
                    .get_BlockAllInboundTraffic(profile)
                    .is_ok_and(|b| b.as_bool())
                {
                    block_all_profiles |= profile.0;
                    blocking_profiles |= profile.0;
                } else if policy.get_DefaultInboundAction(profile) == Ok(NET_FW_ACTION_BLOCK) {
                    blocking_profiles |= profile.0;
                }
            }
        }
    }
    if enabled_profiles == 0 {
        return Ok(vec![]);
    }
    let program = lower(program);
    let mut tracker = FirewallTracker::new(enabled_profiles, blocking_profiles, block_all_profiles);
    firewall.each_rule(|rule| {
        // SAFETY: COM is initialised for as long as `firewall` lives, and with it the rule.
        unsafe {
            let (Ok(direction), Ok(enabled), Ok(profiles), Ok(action), Ok(protocol)) = (
                rule.Direction(),
                rule.Enabled(),
                rule.Profiles(),
                rule.Action(),
                rule.Protocol(),
            ) else {
                return Ok(());
            };
            let name = rule.Name().map(|n| n.to_string()).unwrap_or_default();
            let app_name = rule.ApplicationName().ok().map(|b| b.to_string());
            let local_ports = rule.LocalPorts().ok().map(|b| b.to_string());
            let remote_addrs = rule.RemoteAddresses().ok().map(|b| b.to_string());
            tracker.record(
                RuleSummary {
                    name: &name,
                    direction,
                    enabled: enabled.as_bool(),
                    profiles,
                    action,
                    protocol,
                    app_name: app_name.as_deref(),
                    local_ports: local_ports.as_deref(),
                    remote_addresses: remote_addrs.as_deref(),
                },
                &program,
            );
        }
        Ok(())
    })?;
    Ok(tracker.finish())
}

/// Lets `program` through, because somebody asked: the block rules for it and no other program are
/// switched off, and where nothing allows it yet, a rule like setup's does. Every other rule stays
/// as it is. Needs administrator rights; what still stands in the way afterwards is the error.
pub fn allow(program: &Path) -> Result<()> {
    let firewall = Policy::open()?;
    firewall
        .unblock(program)
        .context("Windows did not let Rubylight switch off the rule that blocks it")?;
    if !problems(program, 0)?.is_empty() {
        firewall
            .add(RULE, program, NET_FW_ACTION_ALLOW)
            .context("Windows did not let Rubylight add its rule")?;
    }
    let left = problems(program, 0)?;
    ensure!(left.is_empty(), "{}", left.join("; "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_rule_matcher_handles_env_vars_block_all_and_port_restrictions() {
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        assert!(rule_applies(
            Some(r"%ProgramFiles%\Butterpollo\butterpollo.exe"),
            Some("*"),
            Some("*"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
        assert!(rule_applies(None, None, None, NET_FW_ACTION_BLOCK, prog,));
        assert!(!rule_applies(
            Some(prog),
            Some("80"),
            Some("*"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
        assert!(!rule_applies(
            Some(prog),
            Some("*"),
            Some("192.168.1.99"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
    }

    #[test]
    fn a_program_without_rules_is_reported_when_the_firewall_is_on() {
        let problems = super::problems(
            std::path::Path::new(r"C:\no\such\butterpollo-firewall-probe.exe"),
            47989,
        )
        .unwrap();
        // Either the firewall is off on this network, or nothing allows the probe.
        assert!(problems.len() <= 1);
        let installed = std::path::Path::new(r"C:\Program Files\Butterpollo\butterpollo.exe");
        if installed.exists() {
            // The installer's rule allows the installed host.
            assert_eq!(
                super::problems(installed, 47989).unwrap(),
                Vec::<String>::new()
            );
        }
        assert!(
            problems
                .iter()
                .all(|p| p.starts_with("No Windows Firewall rule") || p == BLOCKS_ALL)
        );
    }

    #[test]
    fn only_rules_that_name_the_program_are_its_own() {
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        assert!(names(Some(prog), prog));
        assert!(names(
            Some(r"%ProgramFiles%\Butterpollo\butterpollo.exe"),
            prog
        ));
        // A rule for every program or for another one is not Rubylight's to switch off.
        assert!(!names(None, prog));
        assert!(!names(Some(" "), prog));
        assert!(!names(Some(r"d:\portable\butterpollo.exe"), prog));
    }

    #[test]
    fn where_windows_blocks_everything_no_rule_is_blamed() {
        let mut tracker = FirewallTracker::new(
            NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PUBLIC.0,
        );
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        tracker.record(
            RuleSummary {
                name: "Rubylight",
                direction: NET_FW_RULE_DIR_IN,
                enabled: true,
                profiles: NET_FW_PROFILE2_ALL.0,
                action: NET_FW_ACTION_ALLOW,
                protocol: NET_FW_IP_PROTOCOL_ANY.0,
                app_name: Some(prog),
                local_ports: None,
                remote_addresses: None,
            },
            prog,
        );
        assert_eq!(tracker.finish(), [BLOCKS_ALL]);
    }

    /// Adds block rules for two programs that don't exist to this PC's firewall and takes them out
    /// again. It never lets anything in. Needs administrator rights:
    /// `cargo test -p butterpollo-win-io -- --ignored firewall`.
    #[test]
    #[ignore = "adds and removes block rules in this PC's firewall"]
    fn only_the_block_rules_of_the_program_itself_are_switched_off() {
        const PROBE: &str = "Rubylight firewall probe";
        let program = Path::new(r"C:\no\such\rubylight-firewall-probe.exe");
        let other = Path::new(r"C:\no\such\another-firewall-probe.exe");
        let firewall = Policy::open().unwrap();
        let left = || {
            let mut left = 0;
            let counted = firewall.each_rule(|rule| {
                // SAFETY: COM is initialised for as long as `firewall` lives.
                left += usize::from(unsafe { rule.Name() }.is_ok_and(|name| name == PROBE));
                Ok(())
            });
            counted.map(|()| left).unwrap()
        };
        let blocked = |program: &Path| {
            let found = problems(program, 0).unwrap();
            found.iter().any(|problem| problem.contains(PROBE))
        };
        let added = [program, other].map(|path| firewall.add(PROBE, path, NET_FW_ACTION_BLOCK));
        let before = [program, other].map(blocked);
        let unblocked = firewall.unblock(program);
        let after = [program, other].map(blocked);
        // Whatever the result, both rules go again before it is judged.
        for _ in 0..left() {
            // SAFETY: as above.
            unsafe { firewall.policy.Rules().unwrap().Remove(&BSTR::from(PROBE)) }.unwrap();
        }
        for done in added.into_iter().chain([unblocked]) {
            done.unwrap();
        }
        assert_eq!(before, [true, true]);
        assert_eq!(after, [false, true]);
        assert_eq!(left(), 0);
    }

    #[test]
    fn tracker_ignores_disabled_profiles_and_requires_both_tcp_and_udp_across_blocking_profiles() {
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        let allow_rule = |profiles, protocol| RuleSummary {
            name: "Rubylight",
            direction: NET_FW_RULE_DIR_IN,
            enabled: true,
            profiles,
            action: NET_FW_ACTION_ALLOW,
            protocol,
            app_name: Some(prog),
            local_ports: Some("*"),
            remote_addresses: Some("*"),
        };

        // Only Public is enabled and blocking; a Private-only allow rule must NOT hide Public block.
        let mut tracker =
            FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, NET_FW_PROFILE2_PUBLIC.0, 0);
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PRIVATE.0, NET_FW_IP_PROTOCOL_ANY.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // TCP-only allow rule leaves UDP uncovered.
        let mut tracker =
            FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, NET_FW_PROFILE2_PUBLIC.0, 0);
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // Separate TCP + UDP rules cover Public; Private-only missing if both are blocking.
        let mut tracker = FirewallTracker::new(
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            0,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // Adding Private ANY covers both Private and Public.
        let mut tracker = FirewallTracker::new(
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            0,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PRIVATE.0, NET_FW_IP_PROTOCOL_ANY.0),
            prog,
        );
        assert!(tracker.finish().is_empty());

        // ICMP-only block rule does not block TCP/UDP streaming, while UDP block rule does.
        let mut tracker = FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, 0, 0);
        tracker.record(
            RuleSummary {
                name: "Block ICMP",
                action: NET_FW_ACTION_BLOCK,
                ..allow_rule(NET_FW_PROFILE2_PUBLIC.0, 1)
            },
            prog,
        );
        assert!(tracker.finish().is_empty());

        let mut tracker = FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, 0, 0);
        tracker.record(
            RuleSummary {
                name: "Block UDP",
                action: NET_FW_ACTION_BLOCK,
                ..allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0)
            },
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);
    }

    #[test]
    fn variant_rule_ignores_non_dispatch_variants() {
        let mut variant = VARIANT::default();
        // SAFETY: Setting the integer variant tag and value on a fresh local VARIANT is safe.
        unsafe {
            (*variant.Anonymous.Anonymous).vt = VT_I4;
            (*variant.Anonymous.Anonymous).Anonymous.lVal = 42;
            assert!(variant_rule(&variant).is_none());
        }
    }
}
