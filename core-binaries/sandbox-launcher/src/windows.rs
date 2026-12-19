use crate::policy::ValidatedPolicy;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const MIN_WINDOWS_VERSION: &str = "Windows 10 / Server 2019 (AppContainer + Job Objects)";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowsSandboxPlan {
    pub profile_name: String,
    pub allow_private_loopback_proxy: bool,
    pub allow_read: Vec<PathBuf>,
    pub allow_write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
}

pub fn build_appcontainer_profile_name(pid: u32, sequence: u64) -> String {
    // CreateAppContainerProfile requires a moniker <= 64 characters.
    let raw = format!("TradeAssembly.Plugin.{pid}.{sequence}");
    raw.chars().take(64).collect()
}

pub fn build_windows_plan(
    policy: &ValidatedPolicy,
    executable: &Path,
    pid: u32,
    sequence: u64,
) -> Result<WindowsSandboxPlan, String> {
    let mut read_set: BTreeSet<PathBuf> = BTreeSet::new();
    let mut write_set: BTreeSet<PathBuf> = BTreeSet::new();

    if let Some(parent) = executable.parent() {
        read_set.insert(parent.to_path_buf());
    }
    for raw in &policy.allow_read {
        read_set.insert(PathBuf::from(raw));
    }
    for raw in &policy.allow_write {
        write_set.insert(PathBuf::from(raw));
    }

    let deny_read: Vec<PathBuf> = policy.deny_read.iter().map(PathBuf::from).collect();
    let deny_write: Vec<PathBuf> = policy.deny_write.iter().map(PathBuf::from).collect();

    Ok(WindowsSandboxPlan {
        profile_name: build_appcontainer_profile_name(pid, sequence),
        allow_private_loopback_proxy: policy.needs_proxy(),
        allow_read: read_set.into_iter().collect(),
        allow_write: write_set.into_iter().collect(),
        deny_read,
        deny_write,
    })
}

pub fn encode_windows_command_line(
    executable: &Path,
    args: &[std::ffi::OsString],
) -> Result<Vec<u16>, String> {
    let mut out = String::new();
    append_windows_arg(&mut out, executable.to_string_lossy().as_ref())?;
    for arg in args {
        out.push(' ');
        append_windows_arg(&mut out, arg.to_string_lossy().as_ref())?;
    }
    let mut wide: Vec<u16> = out.encode_utf16().collect();
    wide.push(0);
    Ok(wide)
}

fn append_windows_arg(dest: &mut String, arg: &str) -> Result<(), String> {
    if arg.contains('\0') {
        return Err("NUL byte is invalid in Windows process argument".to_string());
    }
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        dest.push_str(arg);
        return Ok(());
    }
    dest.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                dest.push('\\');
            }
            backslashes = 0;
            dest.push('"');
        } else {
            for _ in 0..backslashes {
                dest.push('\\');
            }
            backslashes = 0;
            dest.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        dest.push('\\');
    }
    dest.push('"');
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn run_native_windows(
    invocation: &crate::ParsedInvocation,
) -> Result<std::process::ExitCode, String> {
    use crate::proxy::AllowlistProxy;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicU64, Ordering};

    static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

    type Handle = *mut c_void;
    type HResult = i32;
    type Bool = i32;
    type Dword = u32;
    type Psid = *mut c_void;

    const MAX_PATH_BUF: usize = 260;
    const JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION: u32 = 0x0000_0400;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
    const WIN_CAPABILITY_PRIVATE_NETWORK_CLIENT_SERVER_SID: u32 = 88;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_EXECUTE: u32 = 0x2000_0000;
    const GRANT_ACCESS: u32 = 1;
    const REVOKE_ACCESS: u32 = 4;
    const DENY_ACCESS: u32 = 3;
    const SUB_CONTAINERS_AND_OBJECTS_INHERIT: u32 = 0x3;
    const TRUSTEE_IS_SID: u32 = 0;
    const TRUSTEE_IS_UNKNOWN: u32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    struct SidAndAttributes {
        sid: Psid,
        attributes: Dword,
    }

    #[repr(C)]
    struct SecurityCapabilities {
        app_container_sid: Psid,
        capabilities: *mut SidAndAttributes,
        capability_count: Dword,
        reserved: Dword,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: Dword,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: Dword,
        dw_y: Dword,
        dw_x_size: Dword,
        dw_y_size: Dword,
        dw_x_count_chars: Dword,
        dw_y_count_chars: Dword,
        dw_fill_attribute: Dword,
        dw_flags: Dword,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: Dword,
        dw_thread_id: Dword,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: Dword,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: Dword,
        affinity: usize,
        priority_class: Dword,
        scheduling_class: Dword,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct TrusteeW {
        p_multiple_trustee: *mut c_void,
        multiple_trustee_operation: u32,
        trustee_form: u32,
        trustee_type: u32,
        ptstr_name: *mut u16,
    }

    #[repr(C)]
    struct ExplicitAccessW {
        grf_access_permissions: Dword,
        grf_access_mode: u32,
        grf_inheritance: Dword,
        trustee: TrusteeW,
    }

    #[link(name = "userenv")]
    extern "system" {
        fn CreateAppContainerProfile(
            psz_app_container_name: *const u16,
            psz_display_name: *const u16,
            psz_description: *const u16,
            p_capabilities: *const SidAndAttributes,
            dw_capability_count: Dword,
            ppsid_app_container_sid: *mut Psid,
        ) -> HResult;
        fn DeleteAppContainerProfile(psz_app_container_name: *const u16) -> HResult;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn FreeSid(p_sid: Psid) -> Psid;
        fn CreateWellKnownSid(
            well_known_sid_type: u32,
            domain_sid: Psid,
            p_sid: Psid,
            cb_sid: *mut Dword,
        ) -> Bool;
        fn GetNamedSecurityInfoW(
            p_object_name: *const u16,
            object_type: u32,
            security_info: Dword,
            ppsid_owner: *mut Psid,
            ppsid_group: *mut Psid,
            pp_dacl: *mut *mut c_void,
            pp_sacl: *mut *mut c_void,
            pp_security_descriptor: *mut *mut c_void,
        ) -> Dword;
        fn SetEntriesInAclW(
            c_count_of_explicit_entries: Dword,
            p_list_of_explicit_entries: *mut ExplicitAccessW,
            old_acl: *mut c_void,
            new_acl: *mut *mut c_void,
        ) -> Dword;
        fn SetNamedSecurityInfoW(
            p_object_name: *mut u16,
            object_type: u32,
            security_info: Dword,
            psid_owner: Psid,
            psid_group: Psid,
            p_dacl: *mut c_void,
            p_sacl: *mut c_void,
        ) -> Dword;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CloseHandle(h_object: Handle) -> Bool;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: Dword,
        ) -> Bool;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut c_void,
            dw_attribute_count: Dword,
            dw_flags: Dword,
            lp_size: *mut usize,
        ) -> Bool;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut c_void,
            dw_flags: Dword,
            attribute: usize,
            lp_value: *const c_void,
            cb_size: usize,
            lp_previous_value: *mut c_void,
            lp_return_size: *mut usize,
        ) -> Bool;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *mut c_void,
            lp_thread_attributes: *mut c_void,
            b_inherit_handles: Bool,
            dw_creation_flags: Dword,
            lp_environment: *const c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> Bool;
        fn ResumeThread(h_thread: Handle) -> Dword;
        fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: Dword) -> Dword;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut Dword) -> Bool;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        let mut out: Vec<u16> = s.encode_utf16().collect();
        out.push(0);
        out
    }

    struct ProfileGuard {
        name_wide: Vec<u16>,
        sid: Psid,
        acl_paths: Vec<Vec<u16>>,
    }

    impl Drop for ProfileGuard {
        fn drop(&mut self) {
            for path_wide in self.acl_paths.iter_mut() {
                unsafe {
                    let mut existing_dacl: *mut c_void = std::ptr::null_mut();
                    let mut sd: *mut c_void = std::ptr::null_mut();
                    if GetNamedSecurityInfoW(
                        path_wide.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut existing_dacl,
                        std::ptr::null_mut(),
                        &mut sd,
                    ) == 0
                    {
                        let mut ea = ExplicitAccessW {
                            grf_access_permissions: 0,
                            grf_access_mode: REVOKE_ACCESS,
                            grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                            trustee: TrusteeW {
                                p_multiple_trustee: std::ptr::null_mut(),
                                multiple_trustee_operation: 0,
                                trustee_form: TRUSTEE_IS_SID,
                                trustee_type: TRUSTEE_IS_UNKNOWN,
                                ptstr_name: self.sid as *mut u16,
                            },
                        };
                        let mut new_dacl: *mut c_void = std::ptr::null_mut();
                        if SetEntriesInAclW(1, &mut ea, existing_dacl, &mut new_dacl) == 0 {
                            let _ = SetNamedSecurityInfoW(
                                path_wide.as_mut_ptr(),
                                SE_FILE_OBJECT,
                                DACL_SECURITY_INFORMATION,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                new_dacl,
                                std::ptr::null_mut(),
                            );
                            LocalFree(new_dacl);
                        }
                        if !sd.is_null() {
                            LocalFree(sd);
                        }
                    }
                }
            }
            unsafe {
                if !self.sid.is_null() {
                    FreeSid(self.sid);
                }
                DeleteAppContainerProfile(self.name_wide.as_ptr());
            }
        }
    }

    fn apply_acl(
        guard: &mut ProfileGuard,
        path: &Path,
        perms: Dword,
        mode: u32,
    ) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        unsafe {
            let mut existing_dacl: *mut c_void = std::ptr::null_mut();
            let mut sd: *mut c_void = std::ptr::null_mut();
            let status = GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut existing_dacl,
                std::ptr::null_mut(),
                &mut sd,
            );
            if status != 0 {
                return Err(format!("GetNamedSecurityInfoW failed ({status})"));
            }
            let mut ea = ExplicitAccessW {
                grf_access_permissions: perms,
                grf_access_mode: mode,
                grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                trustee: TrusteeW {
                    p_multiple_trustee: std::ptr::null_mut(),
                    multiple_trustee_operation: 0,
                    trustee_form: TRUSTEE_IS_SID,
                    trustee_type: TRUSTEE_IS_UNKNOWN,
                    ptstr_name: guard.sid as *mut u16,
                },
            };
            let mut new_dacl: *mut c_void = std::ptr::null_mut();
            let acl_status = SetEntriesInAclW(1, &mut ea, existing_dacl, &mut new_dacl);
            if acl_status != 0 {
                if !sd.is_null() {
                    LocalFree(sd);
                }
                return Err(format!("SetEntriesInAclW failed ({acl_status})"));
            }
            let set_status = SetNamedSecurityInfoW(
                wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_dacl,
                std::ptr::null_mut(),
            );
            LocalFree(new_dacl);
            if !sd.is_null() {
                LocalFree(sd);
            }
            if set_status != 0 {
                return Err(format!("SetNamedSecurityInfoW failed ({set_status})"));
            }
        }
        guard.acl_paths.push(wide);
        Ok(())
    }

    let policy = ValidatedPolicy::from_file(&invocation.settings)?;
    let proxy = if policy.needs_proxy() {
        Some(
            AllowlistProxy::start(policy.clone())
                .map_err(|_| "proxy startup failed".to_string())?,
        )
    } else {
        None
    };

    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let plan = build_windows_plan(&policy, &invocation.executable, std::process::id(), seq)?;
    let name_wide = to_wide(&plan.profile_name);
    let display_wide = to_wide("TradeAssembly Plugin Sandbox");
    let desc_wide = to_wide("Isolated TradeAssembly plugin AppContainer");

    let mut private_net_sid_buf = [0u8; 68];
    let mut sid_len = private_net_sid_buf.len() as Dword;
    let mut cap_entry = if plan.allow_private_loopback_proxy {
        let ok = unsafe {
            CreateWellKnownSid(
                WIN_CAPABILITY_PRIVATE_NETWORK_CLIENT_SERVER_SID,
                std::ptr::null_mut(),
                private_net_sid_buf.as_mut_ptr().cast(),
                &mut sid_len,
            )
        };
        if ok == 0 {
            return Err("failed to build private-network AppContainer capability SID".to_string());
        }
        Some(SidAndAttributes {
            sid: private_net_sid_buf.as_mut_ptr().cast(),
            attributes: 0x0000_0004, // SE_GROUP_ENABLED
        })
    } else {
        None
    };

    let mut ac_sid: Psid = std::ptr::null_mut();
    let hr = unsafe {
        CreateAppContainerProfile(
            name_wide.as_ptr(),
            display_wide.as_ptr(),
            desc_wide.as_ptr(),
            cap_entry
                .as_ref()
                .map_or(std::ptr::null(), |c| c as *const SidAndAttributes),
            if cap_entry.is_some() { 1 } else { 0 },
            &mut ac_sid,
        )
    };
    if hr < 0 || ac_sid.is_null() {
        return Err(format!("CreateAppContainerProfile failed: 0x{hr:08x}"));
    }
    let mut guard = ProfileGuard {
        name_wide,
        sid: ac_sid,
        acl_paths: Vec::new(),
    };

    for path in &plan.allow_read {
        apply_acl(
            &mut guard,
            path,
            GENERIC_READ | GENERIC_EXECUTE,
            GRANT_ACCESS,
        )?;
    }
    for path in &plan.allow_write {
        apply_acl(&mut guard, path, GENERIC_READ | GENERIC_WRITE, GRANT_ACCESS)?;
    }
    for path in &plan.deny_read {
        apply_acl(&mut guard, path, GENERIC_READ, DENY_ACCESS)?;
    }
    for path in &plan.deny_write {
        apply_acl(&mut guard, path, GENERIC_WRITE, DENY_ACCESS)?;
    }

    let job = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
    if job.is_null() {
        return Err("CreateJobObjectW failed".to_string());
    }
    struct HandleGuard(Handle);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    let _job_guard = HandleGuard(job);
    let mut job_limits: JobObjectExtendedLimitInformation = unsafe { std::mem::zeroed() };
    job_limits.basic_limit_information.limit_flags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    if unsafe {
        SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS,
            (&job_limits as *const JobObjectExtendedLimitInformation).cast(),
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as Dword,
        )
    } == 0
    {
        return Err("SetInformationJobObject failed".to_string());
    }

    let sec_caps = SecurityCapabilities {
        app_container_sid: guard.sid,
        capabilities: cap_entry
            .as_mut()
            .map_or(std::ptr::null_mut(), |c| c as *mut SidAndAttributes),
        capability_count: if cap_entry.is_some() { 1 } else { 0 },
        reserved: 0,
    };

    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
    }
    if attr_size == 0 || attr_size > MAX_PATH_BUF * 16 {
        return Err("InitializeProcThreadAttributeList size invalid".to_string());
    }
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = attr_buf.as_mut_ptr().cast();
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return Err("InitializeProcThreadAttributeList failed".to_string());
    }
    struct AttrGuard(*mut c_void);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.0);
            }
        }
    }
    let _attr_guard = AttrGuard(attr_list);
    if unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            (&sec_caps as *const SecurityCapabilities).cast(),
            std::mem::size_of::<SecurityCapabilities>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err("UpdateProcThreadAttribute failed".to_string());
    }

    let mut env_map: BTreeMap<String, String> = BTreeMap::new();
    let system = std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?;
    let system_path = PathBuf::from(&system);
    if !system_path.is_absolute() || !system_path.join("System32/cmd.exe").is_file() {
        return Err("SystemRoot invalid".to_string());
    }
    for name in [
        "SystemRoot",
        "WINDIR",
        "ProgramData",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
        "TEMP",
        "TMP",
    ] {
        if let Some(v) = std::env::var_os(name) {
            env_map.insert(name.to_string(), v.to_string_lossy().into_owned());
        }
    }
    env_map.insert(
        "ComSpec".to_string(),
        system_path
            .join("System32/cmd.exe")
            .to_string_lossy()
            .into_owned(),
    );
    let path_joined = std::env::join_paths([
        system_path.join("System32"),
        system_path.clone(),
        system_path.join("System32/Wbem"),
        system_path.join("System32/WindowsPowerShell/v1.0"),
    ])
    .map_err(|_| "PATH construction failed")?;
    env_map.insert(
        "PATH".to_string(),
        path_joined.to_string_lossy().into_owned(),
    );
    if let Some(ref active_proxy) = proxy {
        let proxy_url = format!("http://127.0.0.1:{}", active_proxy.port());
        env_map.insert("HTTP_PROXY".to_string(), proxy_url.clone());
        env_map.insert("HTTPS_PROXY".to_string(), proxy_url.clone());
        env_map.insert("http_proxy".to_string(), proxy_url.clone());
        env_map.insert("https_proxy".to_string(), proxy_url.clone());
        env_map.insert("ALL_PROXY".to_string(), proxy_url);
        env_map.insert("NO_PROXY".to_string(), String::new());
        env_map.insert("no_proxy".to_string(), String::new());
    }
    let mut env_wide: Vec<u16> = Vec::new();
    for (k, v) in env_map {
        env_wide.extend(format!("{k}={v}").encode_utf16());
        env_wide.push(0);
    }
    env_wide.push(0);

    let mut cmd_wide = encode_windows_command_line(&invocation.executable, &invocation.args)?;
    let mut startup: StartupInfoExW = unsafe { std::mem::zeroed() };
    startup.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as Dword;
    startup.lp_attribute_list = attr_list;
    let mut proc_info: ProcessInformation = unsafe { std::mem::zeroed() };

    if unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env_wide.as_ptr().cast(),
            std::ptr::null(),
            (&startup as *const StartupInfoExW).cast(),
            &mut proc_info,
        )
    } == 0
    {
        return Err("CreateProcessW under AppContainer failed".to_string());
    }
    let _proc_guard = HandleGuard(proc_info.h_process);
    let _thread_guard = HandleGuard(proc_info.h_thread);

    if unsafe { AssignProcessToJobObject(job, proc_info.h_process) } == 0 {
        return Err("AssignProcessToJobObject failed".to_string());
    }
    if unsafe { ResumeThread(proc_info.h_thread) } == Dword::MAX {
        return Err("ResumeThread failed".to_string());
    }
    unsafe {
        WaitForSingleObject(proc_info.h_process, INFINITE);
    }
    let mut exit_code: Dword = 1;
    let _ = unsafe { GetExitCodeProcess(proc_info.h_process, &mut exit_code) };
    drop(proxy);
    drop(guard);
    Ok(u8::try_from(exit_code)
        .map(ExitCode::from)
        .unwrap_or(ExitCode::FAILURE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{FilesystemPolicy, NetworkPolicy, SandboxSettings, ValidatedPolicy};
    use std::ffi::OsString;

    #[test]
    fn windows_plan_grants_private_net_only_for_allowlisted_proxy_and_caps_moniker() {
        let offline = ValidatedPolicy::from_settings(SandboxSettings::default()).unwrap();
        #[cfg(windows)]
        let exe_path = PathBuf::from(r"C:\Program Files\TradeAssembly\plugin.exe");
        #[cfg(not(windows))]
        let exe_path = PathBuf::from("/opt/tradeassembly/plugin");
        let exe_parent = exe_path.parent().unwrap().to_path_buf();
        let p_off = build_windows_plan(&offline, &exe_path, 999_999, 123_456).unwrap();
        assert!(!p_off.allow_private_loopback_proxy);
        assert!(p_off.profile_name.len() <= 64);
        assert!(p_off.allow_read.contains(&exe_parent));

        let online = ValidatedPolicy::from_settings(SandboxSettings {
            network: NetworkPolicy {
                allowed_domains: vec!["api.alpaca.markets".into()],
                ..Default::default()
            },
            filesystem: FilesystemPolicy {
                allow_write: vec![r"C:\Users\dev\out".into()],
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
        let p_on = build_windows_plan(
            &online,
            Path::new(r"C:\Program Files\TradeAssembly\plugin.exe"),
            42,
            7,
        )
        .unwrap();
        assert!(p_on.allow_private_loopback_proxy);
        assert!(p_on
            .allow_write
            .contains(&PathBuf::from(r"C:\Users\dev\out")));
    }

    #[test]
    fn windows_command_line_quotes_spaces_and_quotes_per_createprocessw() {
        let encoded = encode_windows_command_line(
            Path::new(r"C:\Program Files\TradeAssembly\plugin.exe"),
            &[
                OsString::from("--flag"),
                OsString::from(r#"two words "quoted"\"#),
            ],
        )
        .unwrap();
        let text = String::from_utf16_lossy(&encoded[..encoded.len() - 1]);
        assert_eq!(
            text,
            r#""C:\Program Files\TradeAssembly\plugin.exe" --flag "two words \"quoted\"\\""#
        );
    }
}
