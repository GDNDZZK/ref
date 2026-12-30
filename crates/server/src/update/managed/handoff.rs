//! Only the pinned child receives a writer. No update capability is inheritable,
//! even while another thread is spawning a process with redirected stdio.
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_IO_PENDING, ERROR_NOT_FOUND,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetHandleInformation, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    ACL, GetTokenInformation, PSID, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_TYPE_DISK, GetFileType,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_REJECT_REMOTE_CLIENTS,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateEventW, CreateProcessW, GetCurrentProcess,
    GetProcessId, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, WaitForMultipleObjects,
    WaitForSingleObject,
};

use super::{ManagedPlan, process};
#[cfg(all(test, windows))]
use crate::attachments::tests::pin_probe::{self as pp, Site as S};

const MAX_PLAN: usize = 512 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(90);
const PIPE_BUFFER: u32 = 4096;
const NONCE_LEN: usize = 32;

fn ok(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn pipe_name(nonce: &str) -> Result<Vec<u16>> {
    ensure!(
        nonce.len() == NONCE_LEN
            && nonce
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid update channel name"
    );
    Ok(format!(r"\\.\pipe\ref-update-{nonce}")
        .encode_utf16()
        .chain([0])
        .collect())
}

fn user_sid() -> Result<String> {
    #[repr(C)]
    struct User {
        token: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut user = User {
        token: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut token = null_mut();
    let mut len = 0;
    let mut text = null_mut();
    // SAFETY: aligned buffer includes space for the complete SID. Conversion
    // runs while that buffer is live, and the returned local string is copied.
    let sid = unsafe {
        #[cfg(test)] pp::at(S::Token);
        ok(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        #[cfg(test)] pp::at(S::Tokeninfo);
        ok(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut len,
        ))?;
        #[cfg(test)] pp::at(S::Userconvert);
        ok(ConvertSidToStringSidA(user.token.User.Sid, &mut text))?;
        let sid = CStr::from_ptr(text.cast()).to_owned();
        #[cfg(test)] pp::at(S::Userfree);
        ensure!(LocalFree(text.cast()).is_null(), "cannot release SID");
        sid
    };
    #[cfg(test)] pp::at(S::Usertext);
    Ok(sid.into_string()?)
}

pub(crate) fn user_dacl() -> Result<Vec<u8>> {
    Ok(format!("D:P(A;;GA;;;{})\0", user_sid()?).into_bytes())
}

pub(crate) enum ParentPrivacy {
    Private,
    // Process TokenUser, never the untrusted trustee.
    OtherAllow(String),
}

impl ParentPrivacy {
    fn require_private(self) -> Result<()> {
        ensure!(matches!(self, Self::Private), "update handoff is not private");
        Ok(())
    }
}

pub(crate) fn check_private(file: &File) -> Result<()> {
    parent_privacy(file)?.require_private()
}

pub(crate) fn parent_privacy(file: &File) -> Result<ParentPrivacy> {
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};

    let user = user_sid()?;
    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    #[cfg(test)] pp::at(S::Psecurity);
    // SAFETY: the descriptor owns both pointers and all ACEs until LocalFree.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    let result = unsafe { private_acl(owner, acl, &user) };
    #[cfg(test)] let decision = pp::snapshot();
    #[cfg(test)] pp::at(S::Descriptorfree);
    ensure!(
        unsafe { LocalFree(descriptor) }.is_null(),
        "cannot release handoff descriptor"
    );
    #[cfg(test)] pp::restore(decision);
    result
}

// SAFETY: owner and ACL borrow the live security descriptor for the entire check.
unsafe fn private_acl(owner: PSID, acl: *mut ACL, user: &str) -> Result<ParentPrivacy> {
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, GetAce, INHERIT_ONLY_ACE, IsValidAcl, IsValidSid, SID,
    };
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
    };

    let trusted = |sid: PSID, inherit_only: bool| -> Result<bool> {
        #[cfg(test)]
        let (invalid, convert, free, decode, trust) = if pp::site() == Some(S::Ownernull) {
            (S::Ownerinvalid, S::Ownerconvert, S::Ownerfree, S::Ownertext, S::Ownertrust)
        } else if inherit_only {
            (S::Inheritinvalid, S::Inheritconvert, S::Inheritfree, S::Inherittext, S::Inherittrust)
        } else {
            (S::Allowinvalid, S::Allowconvert, S::Allowfree, S::Allowtext, S::Otherallow)
        };
        let mut text = null_mut();
        let name = unsafe {
            ensure!(
                !sid.is_null() && {
                    #[cfg(test)] pp::at(invalid);
                    IsValidSid(sid) != 0
                },
                "invalid handoff SID"
            );
            #[cfg(test)] pp::at(convert);
            ok(ConvertSidToStringSidA(sid, &mut text))?;
            let name = CStr::from_ptr(text.cast()).to_owned();
            #[cfg(test)] pp::at(free);
            ensure!(
                LocalFree(text.cast()).is_null(),
                "cannot release handoff SID"
            );
            name
        };
        #[cfg(test)] pp::at(decode);
        let sid = name.to_str()?;
        #[cfg(test)] pp::at(trust);
        Ok(sid == user
            || matches!(sid, "S-1-5-18" | "S-1-5-32-544")
            || (inherit_only && sid == "S-1-3-0"))
    };
    #[cfg(test)] pp::at(S::Ownernull);
    ensure!(trusted(owner, false)?, "update handoff is not private");
    unsafe {
        #[cfg(test)] pp::at(S::Pdaclnull);
        ensure!(
            !acl.is_null() && {
                #[cfg(test)] pp::at(S::Pdaclinvalid);
                IsValidAcl(acl) != 0
            },
            "invalid handoff DACL"
        );
        for index in 0..(*acl).AceCount {
            let mut entry = null_mut();
            #[cfg(test)] pp::at(S::Pace);
            ok(GetAce(acl, index.into(), &mut entry))?;
            let header = &*entry.cast::<ACE_HEADER>();
            if u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            let size = usize::from(header.AceSize);
            #[cfg(test)] pp::at(S::Pacetype);
            ensure!(
                u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                    && {
                        #[cfg(test)] pp::at(S::Pacesize);
                        size >= size_of::<ACCESS_ALLOWED_ACE>()
                    },
                "unsupported handoff permission"
            );

            // Bound the fixed SID header before reading its variable tail count.
            const START: usize = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            const HEADER: usize = offset_of!(SID, SubAuthority);
            #[cfg(test)] pp::at(S::Pheader);
            let tail = size.checked_sub(START + HEADER).context("invalid handoff SID")?;
            let sid = entry.byte_add(START);
            let count = *sid.byte_add(offset_of!(SID, SubAuthorityCount)).cast::<u8>();
            #[cfg(test)] pp::at(S::Ptail);
            ensure!(usize::from(count) <= tail / size_of::<u32>(), "invalid handoff SID");

            let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
            #[cfg(test)] pp::at(S::Unset);
            if !trusted(sid, inherit_only)? {
                ensure!(!inherit_only, "update handoff is not private");
                return Ok(ParentPrivacy::OtherAllow(user.to_owned()));
            }
        }
    }
    Ok(ParentPrivacy::Private)
}

fn launch(exe: &Path, nonce: &str) -> Result<OwnedHandle> {
    ensure!(exe.is_absolute(), "expected an absolute helper image");
    let image: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    #[cfg(not(test))]
    let args = "--apply-owned ";
    #[cfg(test)]
    let args = "--exact update::managed::handoff::tests::directed_round_trip --skip child-channel:";
    let mut command: Vec<u16> = format!("updater.exe {args}{nonce}")
        .encode_utf16()
        .chain([0])
        .collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: the image and writable command are terminated and remain valid
    // through creation. No handle inheritance, no PATH resolution.
    unsafe {
        ok(CreateProcessW(
            image.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            null(),
            null(),
            &startup,
            &mut info,
        ))?;
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(OwnedHandle::from_raw_handle(info.hProcess))
    }
}

pub(super) fn private_disk(file: &File) -> Result<()> {
    check_disk(file.as_raw_handle())
}

fn check_disk(raw: HANDLE) -> Result<()> {
    let mut flags = 0;
    // SAFETY: both queries validate the handle in this process.
    unsafe {
        ok(GetHandleInformation(raw, &mut flags))?;
        ensure!(
            flags & HANDLE_FLAG_INHERIT == 0 && GetFileType(raw) == FILE_TYPE_DISK,
            "expected a private writer"
        );
    }
    Ok(())
}

fn send_writer(child: &OwnedHandle, writer: &File) -> Result<u64> {
    private_disk(writer)?;
    let mut remote = null_mut();
    // SAFETY: the returned value belongs only to the live child. Never close
    // that value here, even if a subsequent frame write fails.
    unsafe {
        ok(DuplicateHandle(
            GetCurrentProcess(),
            writer.as_raw_handle(),
            child.as_raw_handle(),
            &mut remote,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ))?;
    }
    Ok(remote as usize as u64)
}

#[derive(Debug)]
pub(super) enum GoFailure {
    NotSent(io::Error),
    Uncertain(io::Error),
}

impl From<GoFailure> for io::Error {
    fn from(value: GoFailure) -> Self {
        match value {
            GoFailure::NotSent(e) | GoFailure::Uncertain(e) => e,
        }
    }
}

pub(super) struct Handoff {
    channel: Channel,
    child: OwnedHandle,
}

impl Handoff {
    fn disconnect(self, until: Instant) {
        drop(self.channel);
        let remaining = until.saturating_duration_since(Instant::now()).as_millis() as u32;
        if unsafe { WaitForSingleObject(self.child.as_raw_handle(), remaining) } != WAIT_OBJECT_0 {
            tracing::warn!(
                "updater exit not confirmed; cancellation must preserve any occupied files"
            );
        }
    }

    pub(super) fn reject(self) {
        self.disconnect(Instant::now() + super::apply::PROCESS_EXIT_WAIT);
    }

    pub(super) fn go(self) -> Result<(), GoFailure> {
        if unsafe { WaitForSingleObject(self.child.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(GoFailure::NotSent(io::Error::other(
                "updater unavailable before GO",
            )));
        }
        let until = Instant::now() + READY_TIMEOUT;
        let result = match self.channel.transfer(Operation::Write(b"G"), until) {
            Ok(1) => Ok(()),
            Ok(0) => Err(GoFailure::NotSent(io::ErrorKind::WriteZero.into())),
            Ok(_) => Err(GoFailure::Uncertain(io::Error::other("invalid GO count"))),
            Err(e) => Err(e),
        };
        if matches!(&result, Err(GoFailure::NotSent(_))) {
            self.disconnect(until);
        }
        result
    }
}

pub(super) fn spawn_managed(exe: &Path, writer: &File, plan: &ManagedPlan) -> Result<Handoff> {
    let bytes = serde_json::to_vec(plan)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_PLAN,
        "restart context too large"
    );
    let until = Instant::now() + READY_TIMEOUT;
    let nonce = crate::util::random_hex(NONCE_LEN);
    let channel = Channel::listen(&nonce)?;
    let child = launch(exe, &nonce)?;
    let handshake = (|| -> Result<()> {
        channel.accept(&child, until)?;
        let remote = send_writer(&child, writer)?;
        channel.write_all(&remote.to_le_bytes(), until)?;
        channel.write_all(&(bytes.len() as u32).to_le_bytes(), until)?;
        channel.write_all(&bytes, until)?;
        let mut ready = [0];
        channel.read_exact(&mut ready, until)?;
        ensure!(
            ready == *b"R" && Instant::now() < until,
            "invalid or late updater READY"
        );
        Ok(())
    })();
    let handoff = Handoff { channel, child };
    if let Err(e) = handshake {
        handoff.disconnect(until);
        return Err(e);
    }
    Ok(handoff)
}

enum Operation<'a> {
    Accept(&'a OwnedHandle),
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

pub(super) struct Channel {
    pipe: OwnedHandle,
}

impl Channel {
    fn listen(nonce: &str) -> Result<Self> {
        let name = pipe_name(nonce)?;
        let dacl = user_dacl()?;
        let mut descriptor = null_mut();
        // SAFETY: CreateNamedPipeW copies the descriptor before returning.
        unsafe {
            ok(ConvertStringSecurityDescriptorToSecurityDescriptorA(
                dacl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let raw = CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                &attrs,
            );
            let pipe = if raw == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(OwnedHandle::from_raw_handle(raw))
            };
            ensure!(
                LocalFree(descriptor).is_null(),
                "cannot release pipe descriptor"
            );
            Ok(Self { pipe: pipe? })
        }
    }

    fn connect(nonce: &str) -> Result<Self> {
        let name = pipe_name(nonce)?;
        // SAFETY: the local name is fixed except for lowercase hex. No retry
        // on a competing connection, no impersonation or inherited handles.
        unsafe {
            let raw = CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            );
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Self {
                pipe: OwnedHandle::from_raw_handle(raw),
            })
        }
    }

    fn accept(&self, child: &OwnedHandle, until: Instant) -> Result<()> {
        self.transfer(Operation::Accept(child), until)
            .map_err(io::Error::from)?;
        let mut peer = 0;
        // SAFETY: PID and liveness come from the exact process we created.
        unsafe {
            ok(GetNamedPipeClientProcessId(
                self.pipe.as_raw_handle(),
                &mut peer,
            ))?;
            ensure!(
                peer != 0
                    && peer == GetProcessId(child.as_raw_handle())
                    && WaitForSingleObject(child.as_raw_handle(), 0) == WAIT_TIMEOUT,
                "wrong update client"
            );
        }
        Ok(())
    }

    // A wait timeout only requests cancellation. Always drain the final result
    // while the event, OVERLAPPED and borrowed buffer are still alive.
    fn transfer(&self, op: Operation<'_>, until: Instant) -> Result<usize, GoFailure> {
        use GoFailure::{NotSent, Uncertain};
        if Instant::now() >= until {
            return Err(NotSent(io::ErrorKind::TimedOut.into()));
        }
        let pipe = self.pipe.as_raw_handle();
        // SAFETY: one manual-reset event per I/O. There is no early return
        // between ERROR_IO_PENDING and GetOverlappedResult(..., TRUE).
        unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err(NotSent(io::Error::last_os_error()));
            }
            let event = OwnedHandle::from_raw_handle(event);
            let mut ov = OVERLAPPED {
                hEvent: event.as_raw_handle(),
                ..Default::default()
            };
            let mut handles = [ov.hEvent, null_mut()];
            let pending = &raw mut ov;
            let started = match op {
                Operation::Accept(child) => {
                    handles[1] = child.as_raw_handle();
                    ConnectNamedPipe(pipe, pending)
                }
                Operation::Read(out) => ReadFile(
                    pipe,
                    out.as_mut_ptr(),
                    out.len() as u32,
                    null_mut(),
                    pending,
                ),
                Operation::Write(data) => {
                    WriteFile(pipe, data.as_ptr(), data.len() as u32, null_mut(), pending)
                }
            };
            let mut interrupted = None;
            if started == 0 {
                let err = io::Error::last_os_error();
                let accept = !handles[1].is_null();
                if accept && err.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) {
                    return Ok(0);
                }
                if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(NotSent(err));
                }
                let remaining = until.saturating_duration_since(Instant::now()).as_millis() as u32;
                let wait = WaitForMultipleObjects(
                    if accept { 2 } else { 1 },
                    handles.as_ptr(),
                    0,
                    remaining,
                );
                if wait != WAIT_OBJECT_0 {
                    let reason = if wait == WAIT_TIMEOUT {
                        io::ErrorKind::TimedOut.into()
                    } else {
                        io::Error::other("updater exited or wait failed")
                    };
                    let cancellation = ok(CancelIoEx(pipe, pending));
                    interrupted = Some(match cancellation {
                        Err(e) if e.raw_os_error() != Some(ERROR_NOT_FOUND as i32) => e,
                        _ => reason,
                    });
                }
            }
            let mut done = 0;
            if GetOverlappedResult(pipe, pending, &mut done, 1) == 0 {
                let e = io::Error::last_os_error();
                return Err(Uncertain(interrupted.unwrap_or(e)));
            }
            Ok(done as usize)
        }
    }

    fn read_exact(&self, mut out: &mut [u8], until: Instant) -> io::Result<()> {
        while !out.is_empty() {
            let n = self.transfer(Operation::Read(out), until)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            out = &mut out[n..];
        }
        Ok(())
    }

    fn write_all(&self, mut data: &[u8], until: Instant) -> io::Result<()> {
        while !data.is_empty() {
            let n = self.transfer(Operation::Write(data), until)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[n..];
        }
        Ok(())
    }

    pub(super) fn receive(nonce: &str) -> Result<(Self, File, ManagedPlan)> {
        let until = Instant::now() + READY_TIMEOUT;
        let channel = Self::connect(nonce)?;
        let mut peer = 0;
        unsafe {
            ok(GetNamedPipeServerProcessId(
                channel.pipe.as_raw_handle(),
                &mut peer,
            ))?;
        }
        let mut header = [0; 12];
        channel.read_exact(&mut header, until)?;
        let value = u64::from_le_bytes(header[..8].try_into()?);
        let len = u32::from_le_bytes(header[8..].try_into()?) as usize;
        ensure!(len > 0 && len <= MAX_PLAN, "invalid managed plan size");
        let mut bytes = vec![0; len];
        channel.read_exact(&mut bytes, until)?;
        let plan: ManagedPlan = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid restart context"))?;
        ensure!(
            peer != 0 && peer == plan.process.server_pid,
            "wrong IPC peer"
        );
        let image = std::env::current_exe()?;
        #[cfg(not(test))]
        let image = {
            let app = image.ancestors().nth(4).context("missing updater root")?;
            let helper = app
                .join(".ref-setup")
                .join("work")
                .join(plan.tx_id.to_string())
                .join("updater.exe");
            ensure!(image == helper, "unexpected updater location");
            app.join("ref-server.exe")
        };
        let created = *plan
            .created
            .first()
            .context("missing server creation time")?;
        process::verify_server(peer, &image, created)?;
        let raw = usize::try_from(value)? as HANDLE;
        ensure!(
            value != 0 && value <= i32::MAX as u64,
            "invalid writer value"
        );
        check_disk(raw)?;
        // SAFETY: the verified server transfers ownership once via DuplicateHandle.
        // adopt() checks the file identity and exclusive lock before use.
        Ok((channel, unsafe { File::from_raw_handle(raw) }, plan))
    }

    pub(super) fn ready(self) -> Result<()> {
        let until = Instant::now() + READY_TIMEOUT;
        self.write_all(b"R", until)?;
        let mut code = [0];
        self.read_exact(&mut code, until)
            .context("lost updater parent before GO")?;
        ensure!(code == *b"G", "no authorization to apply");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::apply::UpdatePlan;
    use ref_win_install::{Digest, Id};
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::System::Threading::GetExitCodeProcess;

    fn with_acl(sddl: &str, check: impl FnOnce(PSID, *mut ACL)) {
        use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, GetSecurityDescriptorOwner};

        let input = std::ffi::CString::new(sddl).unwrap();
        let mut descriptor = null_mut();
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut present = 0;
        let mut defaulted = 0;
        // SAFETY: all fixtures are in memory; both pointers borrow this descriptor.
        unsafe {
            ok(ConvertStringSecurityDescriptorToSecurityDescriptorA(
                input.as_ptr().cast(), SDDL_REVISION_1, &mut descriptor, null_mut(),
            )).unwrap();
            ok(GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)).unwrap();
            ok(GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted)).unwrap();
            assert!(present != 0 && !acl.is_null());
            check(owner, acl);
            assert!(LocalFree(descriptor).is_null());
        }
    }

    #[test]
    fn private_allow_is_not_private() {
        const USER: &str = "S-1-5-21-11-22-33-1001";
        const SERVICE: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
        let user = format!("(A;;FA;;;{USER})");
        for owner in ["SY", "BA"] {
            for grants in [
                format!("{user}(A;;GR;;;WD)"),
                format!("(A;;GR;;;WD){user}"),
                format!("{user}(A;;GW;;;{USER})(A;;FA;;;{SERVICE})(A;OICIIO;FA;;;CO)"),
            ] {
                with_acl(&format!("O:{owner}D:P(A;;FA;;;SY){grants}"), |owner, acl| {
                    let privacy = unsafe { private_acl(owner, acl, USER) }.unwrap();
                    assert!(matches!(&privacy, ParentPrivacy::OtherAllow(u) if u == USER));
                    assert!(privacy.require_private().is_err());
                });
            }
        }

        with_acl(&format!("O:{USER}D:P{user}(A;;FA;;;BA)(A;OICIIO;FA;;;CO)"), |owner, acl| {
            let privacy = unsafe { private_acl(owner, acl, USER) }.unwrap();
            assert!(matches!(privacy, ParentPrivacy::Private));
            privacy.require_private().unwrap();
            assert!(unsafe { private_acl(owner, null_mut(), USER) }.is_err());
        });
        for sddl in [
            format!("O:{SERVICE}D:P{user}(A;;GR;;;WD)"),
            format!("O:WDD:P{user}(A;;GR;;;WD)"),
            format!("O:SYD:P{user}(A;OICIIO;GR;;;WD)(A;;GR;;;WD)"),
        ] {
            with_acl(&sddl, |owner, acl| {
                assert!(unsafe { private_acl(owner, acl, USER) }.is_err());
            });
        }
    }

    fn fixture() -> Result<(File, ManagedPlan)> {
        let image = std::env::current_exe()?;
        let path = std::env::temp_dir().join(format!("ref-writer-{}", crate::util::random_hex(16)));
        let writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .create_new(true)
            .open(&path)?;
        let mut process = UpdatePlan {
            server_pid: std::process::id(),
            server_exe: image,
            server_args: vec![],
            server_cwd: std::env::current_dir()?,
            clients: vec![],
            install_dir: Default::default(),
            staging_root: Default::default(),
            backup_dir: Default::default(),
            macos_app_only: false,
            state_dir: path,
            from_version: "1.0.0".into(),
            to_version: "2.0.0".into(),
        };
        let created = process::capture(&mut process)?;
        Ok((
            writer,
            ManagedPlan {
                install_id: Id([1; 16]),
                tx_id: Id([2; 16]),
                generation: 1,
                archive_sha: Digest([3; 32]),
                process,
                created,
            },
        ))
    }

    fn complete(child: &OwnedHandle) -> Result<()> {
        let mut code = 1;
        unsafe {
            assert_eq!(
                WaitForSingleObject(child.as_raw_handle(), 15_000),
                WAIT_OBJECT_0
            );
            ok(GetExitCodeProcess(child.as_raw_handle(), &mut code))?;
        }
        assert_eq!(code, 0);
        Ok(())
    }

    #[test]
    fn directed_round_trip() -> Result<()> {
        if let Some(arg) =
            std::env::args().find_map(|s| s.strip_prefix("child-channel:").map(str::to_owned))
        {
            let (channel, writer, plan) = Channel::receive(&arg)?;
            channel.ready()?;
            assert_eq!(writer.metadata()?.len(), 0);
            assert_eq!(
                File::open(&plan.process.state_dir)
                    .unwrap_err()
                    .raw_os_error(),
                Some(32)
            );
            drop(writer);
            File::open(plan.process.state_dir)?;
            return Ok(());
        }
        let (writer, plan) = fixture()?;
        let handoff = spawn_managed(&plan.process.server_exe, &writer, &plan)?;
        let child = handoff.child.try_clone()?;
        drop(writer);
        handoff.go().map_err(io::Error::from)?;
        complete(&child)?;
        std::fs::remove_file(plan.process.state_dir)?;
        Ok(())
    }

    fn pair() -> Result<(Channel, Channel)> {
        let nonce = crate::util::random_hex(NONCE_LEN);
        let parent = Channel::listen(&nonce)?;
        let peer = Channel::connect(&nonce)?;
        Ok((parent, peer))
    }

    #[test]
    fn no_go_on_disconnect_or_wrong_byte() -> Result<()> {
        for command in [None, Some(b'R'), Some(b'G')] {
            let (parent, peer) = pair()?;
            let child = std::thread::spawn(move || peer.ready());
            let until = Instant::now() + READY_TIMEOUT;
            let mut ready = [0];
            parent.read_exact(&mut ready, until)?;
            assert_eq!(ready, *b"R");
            if let Some(byte) = command {
                parent.write_all(&[byte], until)?;
            }
            drop(parent);
            assert_eq!(child.join().unwrap().is_ok(), command == Some(b'G'));
        }
        Ok(())
    }

    #[test]
    fn rejects_wrong_peer_or_writer() -> Result<()> {
        for bad in ["plan.json", "1,2,3", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"] {
            assert!(Channel::receive(bad).is_err());
        }
        let (parent, peer) = pair()?;
        assert!(check_disk(parent.pipe.as_raw_handle()).is_err());
        let until = Instant::now() + READY_TIMEOUT;
        parent.write_all(b"short", until)?;
        drop(parent);
        assert!(peer.read_exact(&mut [0; 12], until).is_err());
        let (writer, mut plan) = fixture()?;
        let image = &plan.process.server_exe;
        plan.created[0] ^= 1;
        assert!(spawn_managed(image, &writer, &plan).is_err());
        plan.process.server_pid = 0;
        assert!(spawn_managed(image, &writer, &plan).is_err());
        plan.process.server_args = vec!["x".repeat(MAX_PLAN)];
        assert!(spawn_managed(image, &writer, &plan).is_err());
        drop(writer);
        std::fs::remove_file(plan.process.state_dir)?;
        Ok(())
    }

    #[test]
    fn deadline_includes_plan_write() -> Result<()> {
        let (parent, _stalled_peer) = pair()?;
        let until = Instant::now() + Duration::from_millis(100);
        assert!(parent.write_all(&vec![1; MAX_PLAN], until).is_err());
        assert!(parent.read_exact(&mut [0], until).is_err());
        assert!(matches!(
            parent.transfer(Operation::Write(b"G"), Instant::now()),
            Err(GoFailure::NotSent(_))
        ));
        Ok(())
    }

    fn probe(image: &Path, inherit_all: bool) -> Result<(Channel, OwnedHandle)> {
        use std::os::windows::io::AsHandle;
        use std::process::{Command, Stdio};

        let nonce = crate::util::random_hex(NONCE_LEN);
        let channel = Channel::listen(&nonce)?;
        let test = "update::managed::handoff::tests::parallel_spawn_cannot_inherit";
        let filter = format!("side-channel:{nonce}");
        let child = if inherit_all {
            let image: Vec<u16> = image.as_os_str().encode_wide().chain([0]).collect();
            let mut command: Vec<u16> = format!("probe.exe --exact {test} --skip {filter}")
                .encode_utf16()
                .chain([0])
                .collect();
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            // Deliberately request unrestricted inheritance only in this test child.
            unsafe {
                ok(CreateProcessW(
                    image.as_ptr(),
                    command.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    CREATE_NO_WINDOW,
                    null(),
                    null(),
                    &startup,
                    &mut info,
                ))?;
                drop(OwnedHandle::from_raw_handle(info.hThread));
                OwnedHandle::from_raw_handle(info.hProcess)
            }
        } else {
            let child = Command::new(image)
                .args(["--exact", test, "--skip", &filter])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()?;
            child.as_handle().try_clone_to_owned()?
        };
        let until = Instant::now() + READY_TIMEOUT;
        channel.accept(&child, until)?;
        Ok((channel, child))
    }

    #[test]
    fn parallel_spawn_cannot_inherit() -> Result<()> {
        if let Some(nonce) =
            std::env::args().find_map(|s| s.strip_prefix("side-channel:").map(str::to_owned))
        {
            let side = Channel::connect(&nonce)?;
            let mut code = [0];
            side.read_exact(&mut code, Instant::now() + READY_TIMEOUT)?;
            assert_eq!(code, *b"X");
            return Ok(());
        }
        let (writer, plan) = fixture()?;
        let image = &plan.process.server_exe;
        let nonce = crate::util::random_hex(NONCE_LEN);
        let channel = Channel::listen(&nonce)?;
        let until = Instant::now() + READY_TIMEOUT;
        let before = probe(image, true)?;
        let (wrong, _client) = pair()?;
        assert!(wrong.accept(&before.1, until).is_err());
        let child = launch(image, &nonce)?;
        channel.accept(&child, until)?;
        let connected = probe(image, false)?;
        let remote = send_writer(&child, &writer)?;
        let directed = probe(image, true)?;
        let bytes = serde_json::to_vec(&plan)?;
        channel.write_all(&remote.to_le_bytes(), until)?;
        channel.write_all(&(bytes.len() as u32).to_le_bytes(), until)?;
        channel.write_all(&bytes, until)?;
        let mut ready = [0];
        channel.read_exact(&mut ready, until)?;
        assert_eq!(ready, *b"R");
        drop(writer);
        assert_eq!(
            File::open(&plan.process.state_dir)
                .unwrap_err()
                .raw_os_error(),
            Some(32)
        );
        channel.write_all(b"G", until)?;
        complete(&child)?;
        let mut eof = [0];
        let closed = channel
            .read_exact(&mut eof, Instant::now() + Duration::from_secs(1))
            .unwrap_err();
        assert_ne!(closed.kind(), io::ErrorKind::TimedOut);
        std::fs::remove_file(&plan.process.state_dir)?;
        for (side, probe) in [before, connected, directed] {
            assert_eq!(
                unsafe { WaitForSingleObject(probe.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
            side.write_all(b"X", until)?;
            complete(&probe)?;
        }
        Ok(())
    }
}
