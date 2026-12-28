// Added by Rain Data, not part of the upstream crate.

//! Certificate chain validation against the CA certificates in a file.
//!
//! Schannel can only validate against the system stores, so the handshake runs
//! with manual validation and the chain is built here with an engine whose only
//! trust anchors are the given certificates.

use std::io;
use std::ptr;

use windows_sys::Win32::Security::Authentication::Identity;
use windows_sys::Win32::Security::Cryptography::*;

use super::errors::sec_status_to_io_error;
use super::handshake::SecCtx;

struct Store(HCERTSTORE);

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: opened by `CertOpenStore` and closed only here.
        unsafe { CertCloseStore(self.0, 0) };
    }
}

struct Cert(*mut CERT_CONTEXT);

impl Drop for Cert {
    fn drop(&mut self) {
        // SAFETY: we own one reference returned by `QueryContextAttributesW`.
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

struct Engine(HCERTCHAINENGINE);

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: created by `CertCreateCertificateChainEngine`.
        unsafe { CertFreeCertificateChainEngine(self.0) };
    }
}

struct Chain(*mut CERT_CHAIN_CONTEXT);

impl Drop for Chain {
    fn drop(&mut self) {
        // SAFETY: returned by `CertGetCertificateChain`.
        unsafe { CertFreeCertificateChain(self.0) };
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Checks that the server certificate chains up to one of `roots` (DER), or to
/// the system's roots when there are none, and was issued for `host_name`
/// unless `skip_host_name` is set.
pub(crate) fn verify(
    ctx: &SecCtx,
    roots: &[Vec<u8>],
    host_name: &str,
    skip_host_name: bool,
) -> io::Result<()> {
    let mut cert: *mut CERT_CONTEXT = ptr::null_mut();
    // SAFETY: the context finished its handshake; the attribute returns a
    // certificate context that `Cert` releases.
    let status = unsafe {
        Identity::QueryContextAttributesW(
            ctx.raw(),
            Identity::SECPKG_ATTR_REMOTE_CERT_CONTEXT,
            &mut cert as *mut _ as *mut _,
        )
    };
    if status != windows_sys::Win32::Foundation::SEC_E_OK || cert.is_null() {
        return Err(sec_status_to_io_error(
            status,
            "QueryContextAttributesW(REMOTE_CERT_CONTEXT) failed",
        ));
    }
    let cert = Cert(cert);

    // SAFETY: every pointer passed below outlives its call, and the structures
    // are plain C data for which all-zero is valid.
    unsafe {
        let store = CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            0,
            0,
            CERT_STORE_CREATE_NEW_FLAG,
            ptr::null(),
        );
        if store.is_null() {
            return Err(io::Error::last_os_error());
        }
        let store = Store(store);
        for der in roots {
            check(CertAddEncodedCertificateToStore(
                store.0,
                X509_ASN_ENCODING,
                der.as_ptr(),
                der.len() as u32,
                CERT_STORE_ADD_ALWAYS,
                ptr::null_mut(),
            ))?;
        }

        let mut config: CERT_CHAIN_ENGINE_CONFIG = std::mem::zeroed();
        config.cbSize = size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32;
        config.hExclusiveRoot = store.0;
        // An intermediate CA in the file is trusted as well.
        config.dwExclusiveFlags = CERT_CHAIN_EXCLUSIVE_ENABLE_CA_FLAG;
        // The null engine is the default one, which uses the system stores.
        let mut handle: HCERTCHAINENGINE = std::mem::zeroed();
        let _engine = if roots.is_empty() {
            None
        } else {
            check(CertCreateCertificateChainEngine(&config, &mut handle))?;
            Some(Engine(handle))
        };

        let mut usage = [szOID_PKIX_KP_SERVER_AUTH as *mut u8];
        let mut para: CERT_CHAIN_PARA = std::mem::zeroed();
        para.cbSize = size_of::<CERT_CHAIN_PARA>() as u32;
        para.RequestedUsage.dwType = USAGE_MATCH_TYPE_OR;
        para.RequestedUsage.Usage.cUsageIdentifier = 1;
        para.RequestedUsage.Usage.rgpszUsageIdentifier = usage.as_mut_ptr();
        let mut chain: *mut CERT_CHAIN_CONTEXT = ptr::null_mut();
        check(CertGetCertificateChain(
            handle,
            cert.0,
            ptr::null(),
            // Intermediate certificates sent by the server.
            (*cert.0).hCertStore,
            &para,
            0,
            ptr::null(),
            &mut chain,
        ))?;
        let chain = Chain(chain);

        let mut name: Vec<u16> = host_name.encode_utf16().chain([0]).collect();
        let mut https: HTTPSPolicyCallbackData = std::mem::zeroed();
        https.Anonymous.cbSize = size_of::<HTTPSPolicyCallbackData>() as u32;
        https.dwAuthType = AUTHTYPE_SERVER;
        https.pwszServerName = name.as_mut_ptr();
        if skip_host_name {
            // SECURITY_FLAG_IGNORE_CERT_CN_INVALID
            https.fdwChecks = 0x1000;
        }
        let mut policy: CERT_CHAIN_POLICY_PARA = std::mem::zeroed();
        policy.cbSize = size_of::<CERT_CHAIN_POLICY_PARA>() as u32;
        policy.pvExtraPolicyPara = &mut https as *mut _ as *mut _;
        let mut result: CERT_CHAIN_POLICY_STATUS = std::mem::zeroed();
        result.cbSize = size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
        check(CertVerifyCertificateChainPolicy(
            CERT_CHAIN_POLICY_SSL,
            chain.0,
            &policy,
            &mut result,
        ))?;
        if result.dwError != 0 {
            return Err(io::Error::from_raw_os_error(result.dwError as i32));
        }
    }
    Ok(())
}
