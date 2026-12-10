//! Unified fail-closed kernel peer authentication (`getpeereid`, `LOCAL_PEERTOKEN`,
//! `Security.framework`, `LOCAL_PEERPID` PTY ancestry, and Linux `SO_PEERCRED` fallback).

use std::os::fd::RawFd;

use crate::error::CtlError;

/// Darwin `audit_token_t` (`unsigned int val[8]`, 32 bytes).
pub type AuditToken = [u32; 8];

/// Sentinel invalid Mach `audit_token_t` (`[u32::MAX; 8]`) that MUST always be rejected.
pub const INVALID_AUDIT_TOKEN: AuditToken = [u32::MAX; 8];

/// Maximum parent-PID walk depth for PTY-ancestry checks.
pub const MAX_PID_ANCESTRY_HOPS: usize = 64;

/// Index of effective UID inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_EUID_INDEX: usize = 1;
/// Index of effective GID inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_EGID_INDEX: usize = 2;
/// Index of PID inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_PID_INDEX: usize = 5;
/// Index of `pidversion` inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_PIDVERSION_INDEX: usize = 7;

/// Kernel-derived trust-boundary origin tag for a verified peer connection.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallerOrigin {
    Product(String),
    HumanUi,
    LocalCli,
    AgentMcp,
    PtyDescendant,
}

/// Code-signing identity attributes inspected offline via macOS `Security.framework`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCodeSigningIdentity {
    pub signing_identifier: Option<String>,
    pub team_identifier: Option<String>,
    pub is_adhoc: bool,
    pub is_valid: bool,
}

/// Verified kernel credentials bound to a connection for its entire lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub euid: u32,
    pub egid: u32,
    pub pid: i32,
    pub pidversion: i32,
    pub audit_token: AuditToken,
    pub code_signing: Option<PeerCodeSigningIdentity>,
    pub origin: CallerOrigin,
}

/// Policy knobs controlling optional `Security.framework` and PTY-ancestry checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerAuthPolicy {
    /// When `true` on macOS, verifies the peer's code signature offline via `Security.framework`.
    pub verify_code_signing: bool,
    /// When set alongside `verify_code_signing`, requires an exact Developer ID Team ID match.
    pub required_team_id: Option<String>,
    /// Registered `OwO Mux` PIDs used to detect `CallerOrigin::PtyDescendant`.
    pub mux_pids: Vec<i32>,
    /// Opt-in hardening knob (defaults to `false`; enabled only when `deny_pty_descendants = true`
    /// in `~/.config/owo/mcp-policy.toml`). When `true`, fails closed with `PTY_ANCESTRY_DENIED`
    /// if the peer is a descendant of `mux_pids`.
    pub reject_pty_descendants: bool,
}

/// Validates that a raw 32-byte `audit_token_t` is neither all-zero nor `INVALID_AUDIT_TOKEN`
/// (`[u32::MAX; 8]`), and cross-checks its decoded `euid`, `egid`, and `pid`.
pub fn validate_audit_token_fields(
    audit_token: &AuditToken,
    expected_euid: u32,
    expected_egid: Option<u32>,
    expected_pid: Option<i32>,
) -> Result<(), CtlError> {
    if audit_token.iter().all(|&w| w == 0) {
        return Err(CtlError::PeerAuth(
            "rejected all-zero LOCAL_PEERTOKEN audit token".into(),
        ));
    }
    if *audit_token == INVALID_AUDIT_TOKEN {
        return Err(CtlError::PeerAuth(
            "rejected INVALID_AUDIT_TOKEN ([u32::MAX; 8])".into(),
        ));
    }
    let token_euid = audit_token[AUDIT_TOKEN_EUID_INDEX];
    if token_euid != expected_euid {
        return Err(CtlError::PeerUidMismatch {
            peer_uid: token_euid,
            expected_uid: expected_euid,
        });
    }
    if let Some(egid) = expected_egid {
        let token_egid = audit_token[AUDIT_TOKEN_EGID_INDEX];
        if token_egid != egid {
            return Err(CtlError::PeerAuth(format!(
                "LOCAL_PEERTOKEN egid {token_egid} does not match getpeereid egid {egid}"
            )));
        }
    }
    let token_pid = audit_token[AUDIT_TOKEN_PID_INDEX];
    if token_pid == 0 {
        return Err(CtlError::PeerAuth(
            "LOCAL_PEERTOKEN contains zero pid".into(),
        ));
    }
    if let Some(pid) = expected_pid
        && (pid <= 0 || token_pid != pid as u32)
    {
        return Err(CtlError::PeerAuth(format!(
            "LOCAL_PEERTOKEN pid {token_pid} does not match LOCAL_PEERPID {pid}"
        )));
    }
    Ok(())
}

/// Evaluates fail-closed `Security.framework` code-signing policy against `self_identity`
/// and optional `required_team_id`.
pub fn validate_peer_code_signing(
    self_identity: &PeerCodeSigningIdentity,
    peer_identity: &PeerCodeSigningIdentity,
    required_team_id: Option<&str>,
) -> Result<(), CtlError> {
    if !self_identity.is_valid {
        return Err(CtlError::PeerAuth(
            "current process code signature is invalid".into(),
        ));
    }
    if !peer_identity.is_valid {
        return Err(CtlError::PeerAuth(
            "rejected peer with invalid or untrusted code signature".into(),
        ));
    }
    if peer_identity
        .signing_identifier
        .as_deref()
        .is_none_or(str::is_empty)
    {
        return Err(CtlError::PeerAuth(
            "rejected unsigned peer without kSecCodeInfoIdentifier".into(),
        ));
    }

    let expected_team = required_team_id.filter(|t| !t.is_empty()).or_else(|| {
        if !self_identity.is_adhoc {
            self_identity
                .team_identifier
                .as_deref()
                .filter(|t| !t.is_empty())
        } else {
            None
        }
    });

    if let Some(team) = expected_team {
        if peer_identity.is_adhoc {
            return Err(CtlError::PeerAuth(format!(
                "rejected ad-hoc peer against Developer ID build (expected team {team})"
            )));
        }
        let peer_team = peer_identity
            .team_identifier
            .as_deref()
            .filter(|t| !t.is_empty());
        if peer_team != Some(team) {
            return Err(CtlError::PeerAuth(format!(
                "rejected peer team identifier {peer_team:?} (expected {team})"
            )));
        }
    } else if !self_identity.is_adhoc {
        return Err(CtlError::PeerAuth(
            "current signed process lacks a Developer ID team identifier (fail-closed)".into(),
        ));
    }

    Ok(())
}

/// Verifies a connected `AF_UNIX` stream peer with default fail-closed kernel checks.
pub fn verify_peer(fd: RawFd) -> Result<VerifiedPeer, CtlError> {
    verify_peer_with_policy(fd, &PeerAuthPolicy::default())
}

/// Verifies a connected `AF_UNIX` stream peer with the given [`PeerAuthPolicy`].
pub fn verify_peer_with_policy(
    fd: RawFd,
    policy: &PeerAuthPolicy,
) -> Result<VerifiedPeer, CtlError> {
    #[cfg(target_os = "macos")]
    {
        macos::verify_peer_macos(fd, policy)
    }
    #[cfg(target_os = "linux")]
    {
        linux::verify_peer_linux(fd, policy)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (fd, policy);
        Err(CtlError::PeerAuth(
            "unsupported platform for AF_UNIX peer authentication".into(),
        ))
    }
}

/// Checks whether `child_pid` is a descendant of `ancestor_pid` (bounded to 64 hops).
pub fn is_pid_descendant_of(child_pid: i32, ancestor_pid: i32) -> Result<bool, CtlError> {
    if child_pid <= 0 || ancestor_pid <= 0 {
        return Ok(false);
    }
    if child_pid == ancestor_pid {
        return Ok(true);
    }
    let mut cur = child_pid;
    for _ in 0..MAX_PID_ANCESTRY_HOPS {
        let Some(ppid) = parent_pid(cur)? else {
            return Ok(false);
        };
        if ppid == ancestor_pid {
            return Ok(true);
        }
        if ppid <= 1 || ppid == cur {
            return Ok(false);
        }
        cur = ppid;
    }
    Ok(false)
}

/// Queries the parent PID of `pid`.
pub fn parent_pid(pid: i32) -> Result<Option<i32>, CtlError> {
    #[cfg(target_os = "macos")]
    {
        macos::parent_pid_macos(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::parent_pid_linux(pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashMap;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::os::fd::RawFd;
    use std::ptr;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use super::{
        AuditToken, CallerOrigin, INVALID_AUDIT_TOKEN, PeerAuthPolicy, PeerCodeSigningIdentity,
        VerifiedPeer, is_pid_descendant_of, validate_audit_token_fields,
        validate_peer_code_signing,
    };
    use crate::error::CtlError;

    const LOCAL_PEERPID: c_int = 0x002;
    const LOCAL_PEERTOKEN: c_int = 0x006;

    const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
    const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    const K_SEC_CS_NO_NETWORK_ACCESS: u32 = 1 << 29;
    const K_SEC_CODE_SIGNATURE_ADHOC: u32 = 0x0002;
    const ERR_SEC_SUCCESS: i32 = 0;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const MAX_CF_STRING_BYTES: usize = 1024;
    const MAX_CACHE_ENTRIES: usize = 64;
    const CACHE_TTL: Duration = Duration::from_secs(30);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BsmAuditToken {
        val: [u32; 8],
    }

    #[repr(C)]
    struct CfDictionaryCallBacksOpaque {
        _private: [u8; 0],
    }

    #[link(name = "bsm")]
    unsafe extern "C" {
        fn audit_token_to_euid(atoken: BsmAuditToken) -> libc::uid_t;
        fn audit_token_to_egid(atoken: BsmAuditToken) -> libc::gid_t;
        fn audit_token_to_pid(atoken: BsmAuditToken) -> libc::pid_t;
        fn audit_token_to_pidversion(atoken: BsmAuditToken) -> c_int;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: CfDictionaryCallBacksOpaque;
        static kCFTypeDictionaryValueCallBacks: CfDictionaryCallBacksOpaque;

        fn CFRelease(cf: *const c_void);
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize)
        -> *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const CfDictionaryCallBacksOpaque,
            value_callbacks: *const CfDictionaryCallBacksOpaque,
        ) -> *const c_void;
        fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: *const c_void;
        static kSecCodeInfoIdentifier: *const c_void;
        static kSecCodeInfoTeamIdentifier: *const c_void;
        static kSecCodeInfoFlags: *const c_void;

        fn SecCodeCopySelf(flags: u32, self_code: *mut *const c_void) -> i32;
        fn SecCodeCopyGuestWithAttributes(
            host: *const c_void,
            attributes: *const c_void,
            flags: u32,
            guest: *mut *const c_void,
        ) -> i32;
        fn SecCodeCheckValidity(
            code: *const c_void,
            flags: u32,
            requirement: *const c_void,
        ) -> i32;
        fn SecCodeCopyStaticCode(
            code: *const c_void,
            flags: u32,
            static_code: *mut *const c_void,
        ) -> i32;
        fn SecCodeCopySigningInformation(
            code: *const c_void,
            flags: u32,
            information: *mut *const c_void,
        ) -> i32;
    }

    struct OwnedCfRef(*const c_void);

    impl OwnedCfRef {
        fn new(ptr: *const c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn as_ptr(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for OwnedCfRef {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned non-null CF/Security reference.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn signing_cache() -> &'static Mutex<HashMap<AuditToken, (Instant, PeerCodeSigningIdentity)>> {
        static CACHE: OnceLock<Mutex<HashMap<AuditToken, (Instant, PeerCodeSigningIdentity)>>> =
            OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn cf_dict_string(dict: *const c_void, key: *const c_void) -> Option<String> {
        // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a static CFStringRef.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        // SAFETY: `val` is a valid CFTypeRef.
        if unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
            return None;
        }
        let mut buf = [0u8; MAX_CF_STRING_BYTES];
        // SAFETY: `buf` is writable for `MAX_CF_STRING_BYTES` bytes.
        let ok = unsafe {
            CFStringGetCString(
                val,
                buf.as_mut_ptr().cast::<c_char>(),
                MAX_CF_STRING_BYTES as isize,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
        Some(cstr.to_string_lossy().into_owned())
    }

    fn cf_dict_u32(dict: *const c_void, key: *const c_void) -> Option<u32> {
        // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a static CFStringRef.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        // SAFETY: `val` is a valid CFTypeRef.
        if unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
            return None;
        }
        let mut num: i64 = 0;
        // SAFETY: `num` is a valid writable `i64` matching `K_CF_NUMBER_SINT64_TYPE`.
        let ok = unsafe {
            CFNumberGetValue(
                val,
                K_CF_NUMBER_SINT64_TYPE,
                (&mut num as *mut i64).cast::<c_void>(),
            )
        };
        if ok == 0 {
            return None;
        }
        u32::try_from(num).ok()
    }

    fn inspect_sec_code(code: *const c_void) -> Result<PeerCodeSigningIdentity, CtlError> {
        // SAFETY: `code` is a valid SecCodeRef; offline check via `K_SEC_CS_NO_NETWORK_ACCESS`.
        let valid_status = unsafe { SecCodeCheckValidity(code, K_SEC_CS_NO_NETWORK_ACCESS, ptr::null()) };
        let is_valid = valid_status == ERR_SEC_SUCCESS;

        let mut static_raw: *const c_void = ptr::null();
        // SAFETY: `static_raw` receives a retained SecStaticCodeRef on success.
        let static_status = unsafe { SecCodeCopyStaticCode(code, K_SEC_CS_DEFAULT_FLAGS, &mut static_raw) };
        if static_status != ERR_SEC_SUCCESS {
            return Err(CtlError::PeerAuth(format!(
                "SecCodeCopyStaticCode failed with OSStatus {static_status}"
            )));
        }
        let static_code = OwnedCfRef::new(static_raw).ok_or_else(|| {
            CtlError::PeerAuth("SecCodeCopyStaticCode returned null reference".into())
        })?;

        let mut info_raw: *const c_void = ptr::null();
        // SAFETY: `info_raw` receives a retained CFDictionaryRef on success.
        let info_status = unsafe {
            SecCodeCopySigningInformation(
                static_code.as_ptr(),
                K_SEC_CS_SIGNING_INFORMATION,
                &mut info_raw,
            )
        };
        if info_status != ERR_SEC_SUCCESS {
            return Err(CtlError::PeerAuth(format!(
                "SecCodeCopySigningInformation failed with OSStatus {info_status}"
            )));
        }
        let info = OwnedCfRef::new(info_raw).ok_or_else(|| {
            CtlError::PeerAuth("SecCodeCopySigningInformation returned null dictionary".into())
        })?;

        // SAFETY: `kSecCodeInfo*` are valid static CFStringRef symbols from Security.framework.
        let signing_identifier = unsafe { cf_dict_string(info.as_ptr(), kSecCodeInfoIdentifier) };
        let team_identifier = unsafe { cf_dict_string(info.as_ptr(), kSecCodeInfoTeamIdentifier) };
        let flags = unsafe { cf_dict_u32(info.as_ptr(), kSecCodeInfoFlags) }.unwrap_or(0);
        let is_adhoc = (flags & K_SEC_CODE_SIGNATURE_ADHOC) != 0;

        Ok(PeerCodeSigningIdentity {
            signing_identifier,
            team_identifier,
            is_adhoc,
            is_valid,
        })
    }

    fn query_self_code_signing() -> Result<PeerCodeSigningIdentity, CtlError> {
        let mut self_raw: *const c_void = ptr::null();
        // SAFETY: `self_raw` receives a retained SecCodeRef on success.
        let status = unsafe { SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut self_raw) };
        if status != ERR_SEC_SUCCESS {
            return Err(CtlError::PeerAuth(format!(
                "SecCodeCopySelf failed with OSStatus {status}"
            )));
        }
        let self_code = OwnedCfRef::new(self_raw)
            .ok_or_else(|| CtlError::PeerAuth("SecCodeCopySelf returned null reference".into()))?;
        inspect_sec_code(self_code.as_ptr())
    }

    fn query_peer_code_signing(token: AuditToken) -> Result<PeerCodeSigningIdentity, CtlError> {
        let now = Instant::now();
        if let Ok(mut cache) = signing_cache().lock() {
            if let Some((ts, cached)) = cache.get(&token)
                && now.saturating_duration_since(*ts) <= CACHE_TTL
            {
                return Ok(cached.clone());
            }
            cache.retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= CACHE_TTL);
        }

        let raw_bytes: [u8; 32] = {
            let mut out = [0u8; 32];
            for (idx, word) in token.iter().enumerate() {
                out[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_ne_bytes());
            }
            out
        };

        // SAFETY: `raw_bytes` is a 32-byte `audit_token_t` buffer.
        let cf_data = OwnedCfRef::new(unsafe {
            CFDataCreate(ptr::null(), raw_bytes.as_ptr(), raw_bytes.len() as isize)
        })
        .ok_or_else(|| CtlError::PeerAuth("CFDataCreate failed for audit_token".into()))?;

        // SAFETY: `kSecGuestAttributeAudit` is a valid static CFStringRef.
        let key_ptr = unsafe { kSecGuestAttributeAudit };
        let val_ptr = cf_data.as_ptr();
        let keys = [key_ptr];
        let values = [val_ptr];
        // SAFETY: `keys` and `values` each contain 1 valid CFTypeRef pointer.
        let attrs = OwnedCfRef::new(unsafe {
            CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        })
        .ok_or_else(|| CtlError::PeerAuth("CFDictionaryCreate failed for audit_token".into()))?;

        let mut guest_raw: *const c_void = ptr::null();
        // SAFETY: `attrs` is a valid CFDictionaryRef containing `kSecGuestAttributeAudit`.
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(
                ptr::null(),
                attrs.as_ptr(),
                K_SEC_CS_DEFAULT_FLAGS,
                &mut guest_raw,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return Err(CtlError::PeerAuth(format!(
                "SecCodeCopyGuestWithAttributes failed with OSStatus {status}"
            )));
        }
        let guest = OwnedCfRef::new(guest_raw).ok_or_else(|| {
            CtlError::PeerAuth("SecCodeCopyGuestWithAttributes returned null reference".into())
        })?;
        let identity = inspect_sec_code(guest.as_ptr())?;

        if let Ok(mut cache) = signing_cache().lock() {
            if cache.len() >= MAX_CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(token, (now, identity.clone()));
        }

        Ok(identity)
    }

    pub(super) fn verify_peer_macos(
        fd: RawFd,
        policy: &PeerAuthPolicy,
    ) -> Result<VerifiedPeer, CtlError> {
        let mut peer_uid: libc::uid_t = 0;
        let mut peer_gid: libc::gid_t = 0;
        // SAFETY: `peer_uid` and `peer_gid` are valid stack pointers for `getpeereid`.
        let rc = unsafe { libc::getpeereid(fd, &mut peer_uid, &mut peer_gid) };
        if rc != 0 {
            return Err(CtlError::PeerAuth(format!(
                "getpeereid() failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // SAFETY: `geteuid()` is thread-safe and infallible.
        let expected_uid = unsafe { libc::geteuid() };
        if peer_uid != expected_uid {
            return Err(CtlError::PeerUidMismatch {
                peer_uid,
                expected_uid,
            });
        }

        let mut pid_val: libc::pid_t = 0;
        let mut pid_len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: `pid_val` and `pid_len` match `sizeof(pid_t)`.
        let pid_rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                LOCAL_PEERPID,
                (&mut pid_val as *mut libc::pid_t).cast::<c_void>(),
                &mut pid_len,
            )
        };
        if pid_rc != 0
            || pid_len as usize != std::mem::size_of::<libc::pid_t>()
            || pid_val <= 0
        {
            return Err(CtlError::PeerAuth(format!(
                "LOCAL_PEERPID failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut token_val: AuditToken = [0u32; 8];
        let mut token_len = std::mem::size_of::<AuditToken>() as libc::socklen_t;
        // SAFETY: `token_val` matches Darwin `audit_token_t` (`unsigned int val[8]`, 32 bytes).
        let token_rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token_val.as_mut_ptr().cast::<c_void>(),
                &mut token_len,
            )
        };
        if token_rc != 0 || token_len as usize != std::mem::size_of::<AuditToken>() {
            return Err(CtlError::PeerAuth(format!(
                "mandatory LOCAL_PEERTOKEN failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        if token_val == INVALID_AUDIT_TOKEN {
            return Err(CtlError::PeerAuth(
                "rejected INVALID_AUDIT_TOKEN from LOCAL_PEERTOKEN".into(),
            ));
        }

        let bsm = BsmAuditToken { val: token_val };
        // SAFETY: `bsm` is a valid 32-byte `audit_token_t` value.
        let bsm_euid = unsafe { audit_token_to_euid(bsm) };
        let bsm_egid = unsafe { audit_token_to_egid(bsm) };
        let bsm_pid = unsafe { audit_token_to_pid(bsm) };
        let bsm_pidversion = unsafe { audit_token_to_pidversion(bsm) };

        if bsm_euid != peer_uid {
            return Err(CtlError::PeerUidMismatch {
                peer_uid: bsm_euid,
                expected_uid: peer_uid,
            });
        }
        if bsm_egid != peer_gid {
            return Err(CtlError::PeerAuth(format!(
                "libbsm egid {bsm_egid} != getpeereid egid {peer_gid}"
            )));
        }
        if bsm_pid != pid_val {
            return Err(CtlError::PeerAuth(format!(
                "libbsm pid {bsm_pid} != LOCAL_PEERPID {pid_val}"
            )));
        }
        validate_audit_token_fields(&token_val, expected_uid, Some(peer_gid), Some(pid_val))?;

        let code_signing = if policy.verify_code_signing {
            let self_id = query_self_code_signing()?;
            let peer_id = query_peer_code_signing(token_val)?;
            validate_peer_code_signing(&self_id, &peer_id, policy.required_team_id.as_deref())?;
            Some(peer_id)
        } else {
            None
        };

        let mut is_pty_descendant = false;
        for &mux_pid in &policy.mux_pids {
            if is_pid_descendant_of(pid_val, mux_pid)? {
                is_pty_descendant = true;
                break;
            }
        }
        if is_pty_descendant && policy.reject_pty_descendants {
            return Err(CtlError::PtyAncestryDenied(format!(
                "peer pid {pid_val} is a PTY descendant of a registered OwO Mux process"
            )));
        }

        let origin = if is_pty_descendant {
            CallerOrigin::PtyDescendant
        } else {
            CallerOrigin::LocalCli
        };

        Ok(VerifiedPeer {
            euid: peer_uid,
            egid: peer_gid,
            pid: pid_val,
            pidversion: bsm_pidversion,
            audit_token: token_val,
            code_signing,
            origin,
        })
    }

    pub(super) fn parent_pid_macos(pid: i32) -> Result<Option<i32>, CtlError> {
        if pid <= 0 {
            return Ok(None);
        }
        // SAFETY: `libc::proc_bsdinfo` is a C POD struct where all-zeros is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let buf_size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
        // SAFETY: `info` points to `buf_size` writable bytes for `PROC_PIDTBSDINFO`.
        let ret = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
                buf_size,
            )
        };
        if ret <= 0 {
            return Ok(None);
        }
        Ok(Some(info.pbi_ppid as i32))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::c_void;
    use std::os::fd::RawFd;

    use super::{
        AuditToken, CallerOrigin, PeerAuthPolicy, VerifiedPeer, is_pid_descendant_of,
        validate_audit_token_fields,
    };
    use crate::error::CtlError;

    pub(super) fn verify_peer_linux(
        fd: RawFd,
        policy: &PeerAuthPolicy,
    ) -> Result<VerifiedPeer, CtlError> {
        // SAFETY: `libc::ucred` is a plain C POD struct where all-zeros is valid.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` match `sizeof(struct ucred)` for `SO_PEERCRED`.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast::<c_void>(),
                &mut len,
            )
        };
        if rc != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
            return Err(CtlError::PeerAuth(format!(
                "SO_PEERCRED failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // SAFETY: `geteuid()` is thread-safe and infallible.
        let expected_uid = unsafe { libc::geteuid() };
        if cred.uid != expected_uid {
            return Err(CtlError::PeerUidMismatch {
                peer_uid: cred.uid,
                expected_uid,
            });
        }
        if cred.pid <= 0 {
            return Err(CtlError::PeerAuth(format!(
                "SO_PEERCRED returned invalid pid {}",
                cred.pid
            )));
        }

        let audit_token: AuditToken = [
            cred.uid,
            cred.uid,
            cred.gid,
            cred.uid,
            cred.gid,
            cred.pid as u32,
            0,
            1,
        ];
        validate_audit_token_fields(&audit_token, expected_uid, Some(cred.gid), Some(cred.pid))?;

        let mut is_pty_descendant = false;
        for &mux_pid in &policy.mux_pids {
            if is_pid_descendant_of(cred.pid, mux_pid)? {
                is_pty_descendant = true;
                break;
            }
        }
        if is_pty_descendant && policy.reject_pty_descendants {
            return Err(CtlError::PtyAncestryDenied(format!(
                "peer pid {} is a PTY descendant of a registered OwO Mux process",
                cred.pid
            )));
        }

        let origin = if is_pty_descendant {
            CallerOrigin::PtyDescendant
        } else {
            CallerOrigin::LocalCli
        };

        Ok(VerifiedPeer {
            euid: cred.uid,
            egid: cred.gid,
            pid: cred.pid,
            pidversion: 1,
            audit_token,
            code_signing: None,
            origin,
        })
    }

    pub(super) fn parent_pid_linux(pid: i32) -> Result<Option<i32>, CtlError> {
        if pid <= 0 {
            return Ok(None);
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return Ok(None);
        };
        let Some(rparen) = stat.rfind(')') else {
            return Ok(None);
        };
        let rest = stat.get(rparen + 2..).unwrap_or("");
        let mut fields = rest.split_whitespace();
        let _state = fields.next();
        let Some(ppid_str) = fields.next() else {
            return Ok(None);
        };
        Ok(ppid_str.parse::<i32>().ok())
    }
}
