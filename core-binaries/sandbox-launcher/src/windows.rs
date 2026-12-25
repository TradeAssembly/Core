// Copyright (c) 2026 OptionLab LLC. All rights reserved.

use crate::policy::ValidatedPolicy;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    let Some(stripped) = raw.strip_prefix(r"\\?\") else {
        return path.to_path_buf();
    };
    let bytes = stripped.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// Quote a single Windows command-line argument so `CommandLineToArgvW`
/// reconstructs the exact original string.
pub(crate) fn quote_windows_arg(arg: &OsStr) -> Result<String, String> {
    let text = arg
        .to_str()
        .ok_or_else(|| "non-UTF-8 Windows argument rejected".to_string())?;
    if text.contains('\0') {
        return Err("NUL byte in Windows argument rejected".to_string());
    }
    if !text.is_empty() && !text.chars().any(|ch| ch == ' ' || ch == '\t' || ch == '"') {
        return Ok(text.to_string());
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in text.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    quoted.push('\\');
                }
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    quoted.push('\\');
                }
                quoted.push(ch);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    Ok(quoted)
}

pub(crate) fn build_windows_command_line(
    executable: &Path,
    args: &[OsString],
) -> Result<String, String> {
    let ordinary = strip_verbatim_prefix(executable);
    let mut cmd = quote_windows_arg(ordinary.as_os_str())?;
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote_windows_arg(arg)?);
    }
    Ok(cmd)
}

pub(crate) fn build_unicode_environment_block(
    entries: &[(OsString, OsString)],
) -> Result<Vec<u16>, String> {
    let mut normalized: Vec<(String, String)> = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        let key_str = key
            .to_str()
            .ok_or_else(|| "non-UTF-8 environment key rejected".to_string())?;
        let val_str = value
            .to_str()
            .ok_or_else(|| "non-UTF-8 environment value rejected".to_string())?;
        if key_str.is_empty() || key_str.contains('=') || key_str.contains('\0') {
            return Err("invalid Windows environment variable name".to_string());
        }
        if val_str.contains('\0') {
            return Err("NUL byte in Windows environment variable rejected".to_string());
        }
        normalized.push((key_str.to_string(), val_str.to_string()));
    }
    normalized.sort_by_key(|a| a.0.to_ascii_uppercase());
    normalized.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));

    let mut block = Vec::new();
    for (key, value) in normalized {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Fail closed if any `deny_read` or `deny_write` entry points to a non-existent
/// path nested beneath an existing `allow_read` / `allow_write` directory, since
/// Windows NTFS DACLs cannot be attached to a path before its inode exists.
pub(crate) fn check_nested_missing_denies(policy: &ValidatedPolicy) -> Result<(), String> {
    check_missing_denies_against_allows(&policy.deny_read, &policy.allow_read, "deny_read")?;
    check_missing_denies_against_allows(&policy.deny_write, &policy.allow_write, "deny_write")?;
    Ok(())
}

fn check_missing_denies_against_allows(
    denies: &[String],
    allows: &[String],
    label: &str,
) -> Result<(), String> {
    if denies.is_empty() || allows.is_empty() {
        return Ok(());
    }
    let resolved_allows: Vec<PathBuf> = allows
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect();
    if resolved_allows.is_empty() {
        return Ok(());
    }
    for raw_deny in denies {
        let deny_path = Path::new(raw_deny);
        if std::fs::symlink_metadata(deny_path).is_ok() {
            continue;
        }
        let mut cursor = deny_path.parent();
        while let Some(ancestor) = cursor {
            if let Ok(resolved_ancestor) = std::fs::canonicalize(ancestor) {
                if resolved_allows
                    .iter()
                    .any(|allow| resolved_ancestor.starts_with(allow))
                {
                    return Err(format!(
                        "{label} target '{raw_deny}' does not exist under allowed directory '{}'",
                        resolved_ancestor.display()
                    ));
                }
                break;
            }
            cursor = ancestor.parent();
        }
    }
    Ok(())
}

pub(crate) fn collect_scrubbed_windows_env(
    proxy_port: Option<u16>,
) -> Result<Vec<(OsString, OsString)>, String> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| "SystemRoot environment variable missing".to_string())?;
    let system = PathBuf::from(&system_root);
    let system32 = system.join("System32");
    let cmd_exe = system32.join("cmd.exe");
    if !system.is_absolute() || !cmd_exe.is_file() {
        return Err("invalid SystemRoot directory".to_string());
    }
    let mut entries: Vec<(OsString, OsString)> = Vec::new();
    for name in [
        "SystemRoot",
        "SystemDrive",
        "WINDIR",
        "ProgramData",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
        "TEMP",
        "TMP",
        "SSL_CERT",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            entries.push((OsString::from(name), value));
        }
    }
    entries.push((
        OsString::from("PATHEXT"),
        std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD")),
    ));
    entries.push((OsString::from("ComSpec"), cmd_exe.into_os_string()));
    let path_val = std::env::join_paths([
        system32.clone(),
        system.clone(),
        system32.join("Wbem"),
        system32.join("WindowsPowerShell").join("v1.0"),
    ])
    .map_err(|_| "failed to construct scrubbed PATH".to_string())?;
    entries.push((OsString::from("PATH"), path_val));

    if let Some(port) = proxy_port {
        let proxy_url = OsString::from(format!("http://127.0.0.1:{port}"));
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "http_proxy",
            "https_proxy",
            "ALL_PROXY",
        ] {
            entries.push((OsString::from(key), proxy_url.clone()));
        }
        entries.push((OsString::from("NO_PROXY"), OsString::new()));
        entries.push((OsString::from("no_proxy"), OsString::new()));
    }
    Ok(entries)
}

#[cfg(target_os = "windows")]
mod runtime {
    use super::*;
    use crate::proxy::AllowlistProxy;
    use crate::ParsedInvocation;
    use std::collections::BTreeSet;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::process::ExitCode;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use windows_sys::core::{GUID, PWSTR};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetHandleInformation, GetLastError, LocalFree, SetHandleInformation,
        ERROR_ALREADY_EXISTS, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, WAIT_FAILED,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
        FwpmEngineClose0, FwpmEngineOpen0, FwpmFilterAdd0, FwpmSubLayerAdd0, FWPM_ACTION0,
        FWPM_CONDITION_ALE_PACKAGE_ID, FWPM_CONDITION_IP_PROTOCOL,
        FWPM_CONDITION_IP_REMOTE_ADDRESS, FWPM_CONDITION_IP_REMOTE_PORT, FWPM_DISPLAY_DATA0,
        FWPM_FILTER0, FWPM_FILTER_CONDITION0, FWPM_LAYER_ALE_AUTH_CONNECT_V4,
        FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_SESSION0, FWPM_SESSION_FLAG_DYNAMIC, FWPM_SUBLAYER0,
        FWP_ACTION_BLOCK, FWP_ACTION_PERMIT, FWP_CONDITION_VALUE0, FWP_MATCH_EQUAL, FWP_SID,
        FWP_UINT16, FWP_UINT8, FWP_V4_ADDR_AND_MASK, FWP_V4_ADDR_MASK, FWP_VALUE0,
    };
    use windows_sys::Win32::NetworkManagement::WindowsFirewall::{
        NetworkIsolationGetAppContainerConfig, NetworkIsolationSetAppContainerConfig,
    };
    use windows_sys::Win32::Networking::WinSock::IPPROTO_TCP;
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, DENY_ACCESS,
        EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID,
        TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeleteAppContainerProfile,
        DeriveAppContainerSidFromAppContainerName,
    };
    use windows_sys::Win32::Security::{
        AclSizeInformation, CopySid, CreateWellKnownSid, DeleteAce, EqualSid, FreeSid, GetAce,
        GetAclInformation, GetLengthSid, WinCapabilityPrivateNetworkClientServerSid,
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, INHERITED_ACE, NO_INHERITANCE, OBJECT_INHERIT_ACE, PSID,
        SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapFree};
    use windows_sys::Win32::System::Rpc::RPC_C_AUTHN_DEFAULT;
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SE_GROUP_ENABLED,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcessId, GetExitCodeProcess,
        InitializeProcThreadAttributeList, ResumeThread, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

    fn loopback_config_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn to_wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn hresult_from_win32(err: u32) -> i32 {
        (0x8007_0000_u32 | (err & 0xFFFF)) as i32
    }

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    struct AppContainerGuard {
        profile_name: Vec<u16>,
        app_sid: PSID,
    }

    impl AppContainerGuard {
        fn create(seq: u64) -> Result<Self, String> {
            let pid = unsafe { GetCurrentProcessId() };
            let name_str = format!("TradeAssembly.Sandbox.{pid}.{seq}");
            let profile_name = to_wide_null(OsStr::new(&name_str));
            let display = to_wide_null(OsStr::new("TradeAssembly Sandbox"));
            let description = to_wide_null(OsStr::new("Isolated TradeAssembly plugin sandbox"));

            let mut app_sid: PSID = null_mut();
            let hr = unsafe {
                CreateAppContainerProfile(
                    profile_name.as_ptr(),
                    display.as_ptr(),
                    description.as_ptr(),
                    null(),
                    0,
                    &mut app_sid,
                )
            };
            if hr == hresult_from_win32(ERROR_ALREADY_EXISTS) {
                let derive_hr = unsafe {
                    DeriveAppContainerSidFromAppContainerName(profile_name.as_ptr(), &mut app_sid)
                };
                if derive_hr < 0 || app_sid.is_null() {
                    return Err(format!(
                        "DeriveAppContainerSidFromAppContainerName failed: 0x{:08x}",
                        derive_hr as u32
                    ));
                }
            } else if hr < 0 || app_sid.is_null() {
                return Err(format!(
                    "CreateAppContainerProfile failed: 0x{:08x}",
                    hr as u32
                ));
            }
            Ok(Self {
                profile_name,
                app_sid,
            })
        }

        fn sid(&self) -> PSID {
            self.app_sid
        }
    }

    impl Drop for AppContainerGuard {
        fn drop(&mut self) {
            if !self.app_sid.is_null() {
                unsafe { FreeSid(self.app_sid) };
                self.app_sid = null_mut();
            }
            unsafe {
                let _ = DeleteAppContainerProfile(self.profile_name.as_ptr());
            }
        }
    }

    struct LoopbackExemptionGuard {
        sid_bytes: Vec<u8>,
        active: bool,
    }

    impl LoopbackExemptionGuard {
        fn enable(app_sid: PSID) -> Result<Self, String> {
            let sid_len = unsafe { GetLengthSid(app_sid) };
            if sid_len == 0 {
                return Err("GetLengthSid returned 0".to_string());
            }
            let mut sid_bytes = vec![0u8; sid_len as usize];
            let copied = unsafe { CopySid(sid_len, sid_bytes.as_mut_ptr() as PSID, app_sid) };
            if copied == 0 {
                return Err("CopySid failed".to_string());
            }

            let _lock = loopback_config_lock()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut count: u32 = 0;
            let mut existing: *mut SID_AND_ATTRIBUTES = null_mut();
            let err = unsafe { NetworkIsolationGetAppContainerConfig(&mut count, &mut existing) };
            if err != 0 {
                return Err(format!(
                    "NetworkIsolationGetAppContainerConfig failed (win32={err})"
                ));
            }

            let mut entries: Vec<SID_AND_ATTRIBUTES> = Vec::with_capacity(count as usize + 1);
            if !existing.is_null() && count > 0 {
                let slice = unsafe { std::slice::from_raw_parts(existing, count as usize) };
                for item in slice {
                    if !item.Sid.is_null()
                        && unsafe { EqualSid(item.Sid, sid_bytes.as_ptr() as PSID) } == 0
                    {
                        entries.push(*item);
                    }
                }
            }
            entries.push(SID_AND_ATTRIBUTES {
                Sid: sid_bytes.as_mut_ptr() as PSID,
                Attributes: 0,
            });
            let set_err = unsafe {
                NetworkIsolationSetAppContainerConfig(entries.len() as u32, entries.as_ptr())
            };
            free_network_isolation_config(count, existing);
            if set_err != 0 {
                return Err(format!(
                    "NetworkIsolationSetAppContainerConfig failed (win32={set_err}); loopback exemption requires privilege"
                ));
            }
            Ok(Self {
                sid_bytes,
                active: true,
            })
        }
    }

    impl Drop for LoopbackExemptionGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let _lock = loopback_config_lock()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut count: u32 = 0;
            let mut existing: *mut SID_AND_ATTRIBUTES = null_mut();
            let err = unsafe { NetworkIsolationGetAppContainerConfig(&mut count, &mut existing) };
            if err != 0 {
                return;
            }
            let mut remaining: Vec<SID_AND_ATTRIBUTES> = Vec::new();
            if !existing.is_null() && count > 0 {
                let slice = unsafe { std::slice::from_raw_parts(existing, count as usize) };
                for item in slice {
                    if !item.Sid.is_null()
                        && unsafe { EqualSid(item.Sid, self.sid_bytes.as_ptr() as PSID) } == 0
                    {
                        remaining.push(*item);
                    }
                }
            }
            unsafe {
                let _ = NetworkIsolationSetAppContainerConfig(
                    remaining.len() as u32,
                    if remaining.is_empty() {
                        null()
                    } else {
                        remaining.as_ptr()
                    },
                );
            }
            free_network_isolation_config(count, existing);
            self.active = false;
        }
    }

    fn free_network_isolation_config(count: u32, ptr: *mut SID_AND_ATTRIBUTES) {
        if ptr.is_null() {
            return;
        }
        unsafe {
            let heap = GetProcessHeap();
            let slice = std::slice::from_raw_parts(ptr, count as usize);
            for item in slice {
                if !item.Sid.is_null() {
                    HeapFree(heap, 0, item.Sid as *const c_void);
                }
            }
            HeapFree(heap, 0, ptr as *const c_void);
        }
    }

    struct WfpFenceGuard {
        engine: HANDLE,
    }

    impl WfpFenceGuard {
        fn install(app_sid: PSID, proxy_port: u16, seq: u64) -> Result<Self, String> {
            let mut session_name = to_wide_null(OsStr::new("TradeAssembly Sandbox WFP Session"));
            let session = FWPM_SESSION0 {
                flags: FWPM_SESSION_FLAG_DYNAMIC,
                displayData: FWPM_DISPLAY_DATA0 {
                    name: session_name.as_mut_ptr(),
                    description: null_mut(),
                },
                ..Default::default()
            };
            let mut engine: HANDLE = null_mut();
            let open_err = unsafe {
                FwpmEngineOpen0(
                    null(),
                    RPC_C_AUTHN_DEFAULT as u32,
                    null(),
                    &session,
                    &mut engine,
                )
            };
            if open_err != 0 || engine.is_null() {
                return Err(format!("FwpmEngineOpen0 failed (win32=0x{open_err:08x})"));
            }
            let guard = Self { engine };

            let pid = unsafe { GetCurrentProcessId() };
            let sublayer_u128 = 0x7e4c_91b2_0000_4000_8000_0000_0000_0000_u128
                ^ ((u128::from(pid) << 64) | (u128::from(seq) << 4));
            let sublayer_key = GUID::from_u128(sublayer_u128);
            let mut sublayer_name = to_wide_null(OsStr::new("TradeAssembly Sandbox Sublayer"));
            let sublayer = FWPM_SUBLAYER0 {
                subLayerKey: sublayer_key,
                displayData: FWPM_DISPLAY_DATA0 {
                    name: sublayer_name.as_mut_ptr(),
                    description: null_mut(),
                },
                flags: 0,
                providerKey: null_mut(),
                providerData: Default::default(),
                weight: u16::MAX,
            };
            let sublayer_err = unsafe { FwpmSubLayerAdd0(engine, &sublayer, null_mut()) };
            if sublayer_err != 0 {
                return Err(format!(
                    "FwpmSubLayerAdd0 failed (win32=0x{sublayer_err:08x})"
                ));
            }

            // 1. Permit AppContainer TCP solely to 127.0.0.1:<proxy_port> (weight = 10).
            let mut addr_mask = FWP_V4_ADDR_AND_MASK {
                addr: 0x7F00_0001,
                mask: 0xFFFF_FFFF,
            };
            let mut permit_conditions = [
                condition_sid(FWPM_CONDITION_ALE_PACKAGE_ID, app_sid),
                condition_u8(FWPM_CONDITION_IP_PROTOCOL, IPPROTO_TCP as u8),
                condition_v4_addr_mask(FWPM_CONDITION_IP_REMOTE_ADDRESS, &mut addr_mask),
                condition_u16(FWPM_CONDITION_IP_REMOTE_PORT, proxy_port),
            ];
            let mut permit_name = to_wide_null(OsStr::new("TradeAssembly Permit Proxy"));
            let mut permit_weight = FWP_VALUE0 {
                r#type: FWP_UINT8,
                ..Default::default()
            };
            permit_weight.Anonymous.uint8 = 10;
            let permit_filter = FWPM_FILTER0 {
                filterKey: GUID::from_u128(sublayer_u128 ^ 1),
                displayData: FWPM_DISPLAY_DATA0 {
                    name: permit_name.as_mut_ptr(),
                    description: null_mut(),
                },
                layerKey: FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                subLayerKey: sublayer_key,
                weight: permit_weight,
                numFilterConditions: permit_conditions.len() as u32,
                filterCondition: permit_conditions.as_mut_ptr(),
                action: FWPM_ACTION0 {
                    r#type: FWP_ACTION_PERMIT,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut filter_id = 0u64;
            let permit_err =
                unsafe { FwpmFilterAdd0(engine, &permit_filter, null_mut(), &mut filter_id) };
            if permit_err != 0 {
                return Err(format!(
                    "FwpmFilterAdd0 (permit proxy) failed (win32=0x{permit_err:08x})"
                ));
            }

            // 2. Block all other outbound IPv4 connections from this AppContainer (weight = 1).
            add_block_filter(
                engine,
                FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                sublayer_key,
                GUID::from_u128(sublayer_u128 ^ 2),
                "TradeAssembly Block Direct IPv4",
                app_sid,
            )?;

            // 3. Block all outbound IPv6 connections from this AppContainer (weight = 1).
            add_block_filter(
                engine,
                FWPM_LAYER_ALE_AUTH_CONNECT_V6,
                sublayer_key,
                GUID::from_u128(sublayer_u128 ^ 3),
                "TradeAssembly Block Direct IPv6",
                app_sid,
            )?;

            Ok(guard)
        }
    }

    impl Drop for WfpFenceGuard {
        fn drop(&mut self) {
            if !self.engine.is_null() {
                unsafe {
                    let _ = FwpmEngineClose0(self.engine);
                }
                self.engine = null_mut();
            }
        }
    }

    fn condition_sid(field_key: GUID, sid: PSID) -> FWPM_FILTER_CONDITION0 {
        let mut value = FWP_CONDITION_VALUE0 {
            r#type: FWP_SID,
            ..Default::default()
        };
        value.Anonymous.sid = sid as _;
        FWPM_FILTER_CONDITION0 {
            fieldKey: field_key,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: value,
        }
    }

    fn condition_u8(field_key: GUID, val: u8) -> FWPM_FILTER_CONDITION0 {
        let mut value = FWP_CONDITION_VALUE0 {
            r#type: FWP_UINT8,
            ..Default::default()
        };
        value.Anonymous.uint8 = val;
        FWPM_FILTER_CONDITION0 {
            fieldKey: field_key,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: value,
        }
    }

    fn condition_u16(field_key: GUID, val: u16) -> FWPM_FILTER_CONDITION0 {
        let mut value = FWP_CONDITION_VALUE0 {
            r#type: FWP_UINT16,
            ..Default::default()
        };
        value.Anonymous.uint16 = val;
        FWPM_FILTER_CONDITION0 {
            fieldKey: field_key,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: value,
        }
    }

    fn condition_v4_addr_mask(
        field_key: GUID,
        addr_mask: &mut FWP_V4_ADDR_AND_MASK,
    ) -> FWPM_FILTER_CONDITION0 {
        let mut value = FWP_CONDITION_VALUE0 {
            r#type: FWP_V4_ADDR_MASK,
            ..Default::default()
        };
        value.Anonymous.v4AddrMask = addr_mask as *mut _;
        FWPM_FILTER_CONDITION0 {
            fieldKey: field_key,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: value,
        }
    }

    fn add_block_filter(
        engine: HANDLE,
        layer_key: GUID,
        sublayer_key: GUID,
        filter_key: GUID,
        label: &str,
        app_sid: PSID,
    ) -> Result<(), String> {
        let mut name = to_wide_null(OsStr::new(label));
        let mut condition = condition_sid(FWPM_CONDITION_ALE_PACKAGE_ID, app_sid);
        let mut weight = FWP_VALUE0 {
            r#type: FWP_UINT8,
            ..Default::default()
        };
        weight.Anonymous.uint8 = 1;
        let filter = FWPM_FILTER0 {
            filterKey: filter_key,
            displayData: FWPM_DISPLAY_DATA0 {
                name: name.as_mut_ptr(),
                description: null_mut(),
            },
            layerKey: layer_key,
            subLayerKey: sublayer_key,
            weight,
            numFilterConditions: 1,
            filterCondition: &mut condition,
            action: FWPM_ACTION0 {
                r#type: FWP_ACTION_BLOCK,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut filter_id = 0u64;
        let err = unsafe { FwpmFilterAdd0(engine, &filter, null_mut(), &mut filter_id) };
        if err != 0 {
            return Err(format!(
                "FwpmFilterAdd0 ({label}) failed (win32=0x{err:08x})"
            ));
        }
        Ok(())
    }

    struct AclCleanupGuard {
        sid_bytes: Vec<u8>,
        modified_paths: Vec<PathBuf>,
    }

    impl AclCleanupGuard {
        fn new(app_sid: PSID) -> Result<Self, String> {
            let sid_len = unsafe { GetLengthSid(app_sid) };
            if sid_len == 0 {
                return Err("GetLengthSid returned 0".to_string());
            }
            let mut sid_bytes = vec![0u8; sid_len as usize];
            if unsafe { CopySid(sid_len, sid_bytes.as_mut_ptr() as PSID, app_sid) } == 0 {
                return Err("CopySid failed".to_string());
            }
            Ok(Self {
                sid_bytes,
                modified_paths: Vec::new(),
            })
        }

        fn apply_rule(&mut self, path: &Path, access_mask: u32, deny: bool) -> Result<(), String> {
            let resolved = std::fs::canonicalize(path).map_err(|e| {
                format!(
                    "sandbox filesystem target '{}' unavailable: {e}",
                    path.display()
                )
            })?;
            let is_dir = resolved.is_dir();
            let clean = strip_verbatim_prefix(&resolved);
            let wide = to_wide_null(clean.as_os_str());
            let app_sid = self.sid_bytes.as_ptr() as PSID;

            let mut old_dacl: *mut ACL = null_mut();
            let mut sd: *mut c_void = null_mut();
            let get_err = unsafe {
                GetNamedSecurityInfoW(
                    wide.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    &mut old_dacl,
                    null_mut(),
                    &mut sd,
                )
            };
            if get_err != 0 {
                return Err(format!(
                    "GetNamedSecurityInfoW failed on '{}': win32={get_err}",
                    clean.display()
                ));
            }
            let _sd_guard = LocalFreeGuard(sd);

            let inheritance = if is_dir {
                CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
            } else {
                NO_INHERITANCE
            };
            let ea = EXPLICIT_ACCESS_W {
                grfAccessPermissions: access_mask,
                grfAccessMode: if deny { DENY_ACCESS } else { GRANT_ACCESS },
                grfInheritance: inheritance,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: app_sid as PWSTR,
                },
            };
            let mut new_dacl: *mut ACL = null_mut();
            let acl_err = unsafe { SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl) };
            if acl_err != 0 || new_dacl.is_null() {
                return Err(format!(
                    "SetEntriesInAclW failed on '{}': win32={acl_err}",
                    clean.display()
                ));
            }
            let _new_dacl_guard = LocalFreeGuard(new_dacl as *mut c_void);

            let set_err = unsafe {
                SetNamedSecurityInfoW(
                    wide.as_ptr() as PWSTR,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    new_dacl,
                    null_mut(),
                )
            };
            if set_err != 0 {
                return Err(format!(
                    "SetNamedSecurityInfoW failed on '{}': win32={set_err}",
                    clean.display()
                ));
            }
            if !self
                .modified_paths
                .iter()
                .any(|existing| existing == &clean)
            {
                self.modified_paths.push(clean);
            }
            Ok(())
        }
    }

    impl Drop for AclCleanupGuard {
        fn drop(&mut self) {
            let app_sid = self.sid_bytes.as_ptr() as PSID;
            for path in self.modified_paths.iter().rev() {
                let wide = to_wide_null(path.as_os_str());
                let mut dacl: *mut ACL = null_mut();
                let mut sd: *mut c_void = null_mut();
                let get_err = unsafe {
                    GetNamedSecurityInfoW(
                        wide.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        null_mut(),
                        null_mut(),
                        &mut dacl,
                        null_mut(),
                        &mut sd,
                    )
                };
                if get_err != 0 || dacl.is_null() {
                    if !sd.is_null() {
                        unsafe { LocalFree(sd as _) };
                    }
                    continue;
                }
                let _sd_guard = LocalFreeGuard(sd);

                let mut info = ACL_SIZE_INFORMATION::default();
                let ok = unsafe {
                    GetAclInformation(
                        dacl,
                        (&mut info as *mut ACL_SIZE_INFORMATION) as *mut c_void,
                        std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                        AclSizeInformation,
                    )
                };
                if ok == 0 || info.AceCount == 0 {
                    continue;
                }

                let mut removed = false;
                for idx in (0..info.AceCount).rev() {
                    let mut ace_ptr: *mut c_void = null_mut();
                    if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
                        continue;
                    }
                    let header = unsafe { &*(ace_ptr as *const ACE_HEADER) };
                    if (header.AceFlags as u32 & INHERITED_ACE) != 0 {
                        continue;
                    }
                    if header.AceType as u32 == ACCESS_ALLOWED_ACE_TYPE
                        || header.AceType as u32 == ACCESS_DENIED_ACE_TYPE
                    {
                        let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
                        let sid_ptr = (&ace.SidStart as *const u32) as PSID;
                        if unsafe { EqualSid(sid_ptr, app_sid) } != 0
                            && unsafe { DeleteAce(dacl, idx) } != 0
                        {
                            removed = true;
                        }
                    }
                }
                if removed {
                    unsafe {
                        let _ = SetNamedSecurityInfoW(
                            wide.as_ptr() as PWSTR,
                            SE_FILE_OBJECT,
                            DACL_SECURITY_INFORMATION,
                            null_mut(),
                            null_mut(),
                            dacl,
                            null_mut(),
                        );
                    }
                }
            }
        }
    }

    struct LocalFreeGuard(*mut c_void);

    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { LocalFree(self.0 as _) };
            }
        }
    }

    struct ProcThreadAttrListGuard {
        buf: Vec<u8>,
        initialized: bool,
    }

    impl ProcThreadAttrListGuard {
        fn create(attr_count: u32) -> Result<Self, String> {
            let mut size: usize = 0;
            unsafe {
                InitializeProcThreadAttributeList(
                    LPPROC_THREAD_ATTRIBUTE_LIST::default(),
                    attr_count,
                    0,
                    &mut size,
                );
            }
            if size == 0 {
                return Err("InitializeProcThreadAttributeList size query failed".to_string());
            }
            let mut buf = vec![0u8; size];
            let ok = unsafe {
                InitializeProcThreadAttributeList(
                    buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST,
                    attr_count,
                    0,
                    &mut size,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "InitializeProcThreadAttributeList failed (win32={})",
                    unsafe { GetLastError() }
                ));
            }
            Ok(Self {
                buf,
                initialized: true,
            })
        }

        fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
        }
    }

    impl Drop for ProcThreadAttrListGuard {
        fn drop(&mut self) {
            if self.initialized {
                unsafe {
                    DeleteProcThreadAttributeList(
                        self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
                    )
                };
                self.initialized = false;
            }
        }
    }

    fn collect_inheritable_stdio() -> (HANDLE, HANDLE, HANDLE, Vec<HANDLE>) {
        let mut unique = BTreeSet::new();
        let mut list = Vec::new();
        let resolve =
            |std_id: u32, list: &mut Vec<HANDLE>, unique: &mut BTreeSet<usize>| -> HANDLE {
                let handle = unsafe { GetStdHandle(std_id) };
                if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                    return null_mut();
                }
                let mut flags = 0u32;
                if unsafe { GetHandleInformation(handle, &mut flags) } == 0 {
                    return null_mut();
                }
                if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                    == 0
                {
                    return null_mut();
                }
                if unique.insert(handle as usize) {
                    list.push(handle);
                }
                handle
            };
        let stdin_h = resolve(STD_INPUT_HANDLE, &mut list, &mut unique);
        let stdout_h = resolve(STD_OUTPUT_HANDLE, &mut list, &mut unique);
        let stderr_h = resolve(STD_ERROR_HANDLE, &mut list, &mut unique);
        (stdin_h, stdout_h, stderr_h, list)
    }

    pub fn run_native_windows(invocation: &ParsedInvocation) -> Result<ExitCode, String> {
        let policy = ValidatedPolicy::from_file(&invocation.settings)?;
        check_nested_missing_denies(&policy)?;

        let proxy = if policy.needs_proxy() {
            Some(
                AllowlistProxy::start(policy.clone())
                    .map_err(|_| "proxy startup failed".to_string())?,
            )
        } else {
            None
        };
        let proxy_port = proxy.as_ref().map(AllowlistProxy::port);

        let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let app_container = AppContainerGuard::create(seq)?;

        let mut _loopback_guard = None;
        let mut _wfp_guard = None;
        let mut cap_sid_buf = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut capability = SID_AND_ATTRIBUTES::default();
        let cap_ptr: *mut SID_AND_ATTRIBUTES;
        let cap_count: u32;

        if let Some(port) = proxy_port {
            let mut sid_len = SECURITY_MAX_SID_SIZE;
            if unsafe {
                CreateWellKnownSid(
                    WinCapabilityPrivateNetworkClientServerSid,
                    null_mut(),
                    cap_sid_buf.as_mut_ptr() as PSID,
                    &mut sid_len,
                )
            } == 0
            {
                return Err(format!(
                    "CreateWellKnownSid(87) failed (win32={})",
                    unsafe { GetLastError() }
                ));
            }
            capability.Sid = cap_sid_buf.as_mut_ptr() as PSID;
            capability.Attributes = SE_GROUP_ENABLED as u32;
            cap_ptr = &mut capability;
            cap_count = 1;

            _loopback_guard = Some(LoopbackExemptionGuard::enable(app_container.sid())?);
            _wfp_guard = Some(WfpFenceGuard::install(app_container.sid(), port, seq)?);
        } else {
            cap_ptr = null_mut();
            cap_count = 0;
        }

        let mut acl_guard = AclCleanupGuard::new(app_container.sid())?;
        acl_guard.apply_rule(
            &invocation.executable,
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            false,
        )?;
        for path in &policy.allow_read {
            acl_guard.apply_rule(
                Path::new(path),
                FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
                false,
            )?;
        }
        for path in &policy.allow_write {
            acl_guard.apply_rule(
                Path::new(path),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE,
                false,
            )?;
        }
        for path in &policy.deny_read {
            if std::fs::symlink_metadata(path).is_ok() {
                acl_guard.apply_rule(
                    Path::new(path),
                    FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
                    true,
                )?;
            }
        }
        for path in &policy.deny_write {
            if std::fs::symlink_metadata(path).is_ok() {
                acl_guard.apply_rule(Path::new(path), FILE_GENERIC_WRITE | DELETE, true)?;
            }
        }

        let job = HandleGuard(unsafe { CreateJobObjectW(null(), null()) });
        if job.0.is_null() {
            return Err(format!("CreateJobObjectW failed (win32={})", unsafe {
                GetLastError()
            }));
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION) as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(format!(
                "SetInformationJobObject failed (win32={})",
                unsafe { GetLastError() }
            ));
        }

        let env_entries = collect_scrubbed_windows_env(proxy_port)?;
        let env_block = build_unicode_environment_block(&env_entries)?;
        let mut cmd_line = to_wide_null(OsStr::new(&build_windows_command_line(
            &invocation.executable,
            &invocation.args,
        )?));

        let (stdin_h, stdout_h, stderr_h, mut handle_list) = collect_inheritable_stdio();
        let attr_count = if handle_list.is_empty() { 1 } else { 2 };
        let mut attr_list = ProcThreadAttrListGuard::create(attr_count)?;

        let mut sec_caps = SECURITY_CAPABILITIES {
            AppContainerSid: app_container.sid(),
            Capabilities: cap_ptr,
            CapabilityCount: cap_count,
            Reserved: 0,
        };
        if unsafe {
            UpdateProcThreadAttribute(
                attr_list.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&mut sec_caps as *mut SECURITY_CAPABILITIES) as *const c_void,
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(format!(
                "UpdateProcThreadAttribute(SECURITY_CAPABILITIES) failed (win32={})",
                unsafe { GetLastError() }
            ));
        }
        if !handle_list.is_empty()
            && unsafe {
                UpdateProcThreadAttribute(
                    attr_list.as_mut_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handle_list.as_mut_ptr() as *const c_void,
                    handle_list.len() * std::mem::size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                )
            } == 0
        {
            return Err(format!(
                "UpdateProcThreadAttribute(HANDLE_LIST) failed (win32={})",
                unsafe { GetLastError() }
            ));
        }

        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        if !handle_list.is_empty() {
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.StartupInfo.hStdInput = stdin_h;
            si.StartupInfo.hStdOutput = stdout_h;
            si.StartupInfo.hStdError = stderr_h;
        }
        si.lpAttributeList = attr_list.as_mut_ptr();

        let mut pi = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                null(),
                cmd_line.as_mut_ptr(),
                null(),
                null(),
                if handle_list.is_empty() { 0 } else { 1 },
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                env_block.as_ptr() as *const c_void,
                null(),
                &si.StartupInfo,
                &mut pi,
            )
        };
        if created == 0 {
            return Err(format!("CreateProcessW failed (win32={})", unsafe {
                GetLastError()
            }));
        }
        let process_handle = HandleGuard(pi.hProcess);
        let thread_handle = HandleGuard(pi.hThread);

        if unsafe { AssignProcessToJobObject(job.0, process_handle.0) } == 0 {
            let err = unsafe { GetLastError() };
            unsafe { TerminateProcess(process_handle.0, 1) };
            return Err(format!("AssignProcessToJobObject failed (win32={err})"));
        }
        if unsafe { ResumeThread(thread_handle.0) } == u32::MAX {
            let err = unsafe { GetLastError() };
            unsafe { TerminateProcess(process_handle.0, 1) };
            return Err(format!("ResumeThread failed (win32={err})"));
        }

        let wait_status = unsafe { WaitForSingleObject(process_handle.0, INFINITE) };
        if wait_status != WAIT_OBJECT_0 || wait_status == WAIT_FAILED {
            unsafe { TerminateProcess(process_handle.0, 1) };
            return Err("WaitForSingleObject failed".to_string());
        }
        let mut exit_code = 1u32;
        if unsafe { GetExitCodeProcess(process_handle.0, &mut exit_code) } == 0 {
            return Err("GetExitCodeProcess failed".to_string());
        }
        drop(proxy);
        Ok(ExitCode::from(u8::try_from(exit_code).unwrap_or(1)))
    }
}

#[cfg(target_os = "windows")]
pub(crate) use runtime::run_native_windows;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{FilesystemPolicy, NetworkPolicy, SandboxSettings};

    #[test]
    fn windows_argument_quoting_preserves_spaces_quotes_backslashes_and_metacharacters() {
        assert_eq!(
            quote_windows_arg(OsStr::new("plain-arg")).unwrap(),
            "plain-arg"
        );
        assert_eq!(quote_windows_arg(OsStr::new("")).unwrap(), "\"\"");
        assert_eq!(
            quote_windows_arg(OsStr::new("argument with spaces & ; intact")).unwrap(),
            "\"argument with spaces & ; intact\""
        );
        assert_eq!(
            quote_windows_arg(OsStr::new(r#"a\"b\"c\"#)).unwrap(),
            r#""a\\\"b\\\"c\\""#
        );
        assert!(quote_windows_arg(OsStr::new("bad\0arg")).is_err());
    }

    #[test]
    fn windows_command_line_strips_verbatim_drive_prefix() {
        let cmd = build_windows_command_line(
            Path::new(r"\\?\C:\Program Files\Plugin\run.exe"),
            &[OsString::from("--flag"), OsString::from("two words")],
        )
        .unwrap();
        assert_eq!(
            cmd,
            r#""C:\Program Files\Plugin\run.exe" --flag "two words""#
        );
    }

    #[test]
    fn unicode_environment_block_sorts_case_insensitively_and_null_terminates() {
        let block = build_unicode_environment_block(&[
            (OsString::from("zKey"), OsString::from("2")),
            (OsString::from("aKey"), OsString::from("1")),
            (OsString::from("AKEY"), OsString::from("1b")),
        ])
        .unwrap();
        let decoded: Vec<String> = block[..block.len() - 2]
            .split(|&u| u == 0)
            .map(String::from_utf16_lossy)
            .collect();
        assert_eq!(decoded, vec!["aKey=1", "zKey=2"]);
        assert_eq!(&block[block.len() - 2..], &[0, 0]);
        assert!(build_unicode_environment_block(&[(
            OsString::from("BAD=NAME"),
            OsString::from("val")
        )])
        .is_err());
    }

    #[test]
    fn missing_nested_deny_under_allowed_directory_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().canonicalize().unwrap();
        let policy = ValidatedPolicy::from_settings(SandboxSettings {
            network: NetworkPolicy::default(),
            filesystem: FilesystemPolicy {
                deny_read: vec![allowed
                    .join("does-not-exist/secret.txt")
                    .display()
                    .to_string()],
                allow_read: vec![allowed.display().to_string()],
                allow_write: Vec::new(),
                deny_write: Vec::new(),
            },
            allow_apple_events: false,
        })
        .unwrap();
        assert!(check_nested_missing_denies(&policy).is_err());
    }
}
