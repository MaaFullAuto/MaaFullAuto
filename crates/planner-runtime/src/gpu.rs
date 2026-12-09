//! Resolve persistent Windows display device identities in the Core worker, for this boot.
use crate::{Error, Result};
use planner_core::config::GpuAdapter;

pub(crate) fn core_selector(gpu: &GpuAdapter, core_version: &str) -> Result<String> {
    // Earlier C APIs call std::stoi on the selector. Never pass a LUID to them.
    if !semver::Version::parse(core_version.trim_start_matches('v'))
        .is_ok_and(|v| v >= semver::Version::new(6, 16, 1))
    {
        return Err(Error::Invalid(format!(
            "GPU OCR by adapter identity requires MaaCore 6.16.1 or newer (found {core_version})"
        )));
    }
    #[cfg(windows)]
    {
        let adapters = native::adapters()?;
        let selected = select(gpu, &adapters)?;
        let luid = native::luid(&selected.interface)?;
        let selector = format!("luid:{luid:016X}");
        eprintln!(
            "GPU OCR: {} [{}] -> {selector}",
            selected.description, selected.instance_path
        );
        Ok(selector)
    }
    #[cfg(not(windows))]
    {
        let _ = gpu;
        Err(Error::Invalid(
            "GPU OCR adapter selection requires Windows".into(),
        ))
    }
}

#[cfg(any(windows, test))]
struct Adapter {
    instance_path: String,
    description: String,
    #[cfg(windows)]
    interface: Vec<u16>,
}

#[cfg(any(windows, test))]
fn select<'a>(gpu: &GpuAdapter, adapters: &'a [Adapter]) -> Result<&'a Adapter> {
    if !gpu.instance_path.is_empty()
        && let Some(adapter) = adapters
            .iter()
            .find(|a| a.instance_path.eq_ignore_ascii_case(&gpu.instance_path))
    {
        return Ok(adapter);
    }
    let mut named = adapters.iter().filter(|a| {
        !gpu.description.is_empty() && a.description.eq_ignore_ascii_case(&gpu.description)
    });
    match (named.next(), named.next()) {
        (Some(adapter), None) => Ok(adapter),
        (Some(_), Some(_)) => Err(Error::Invalid(format!(
            "ambiguous GPU OCR description '{}'; set the present device's instance_path",
            gpu.description
        ))),
        _ => Err(Error::Invalid(format!(
            "configured GPU OCR adapter not present (instance_path='{}', description='{}')",
            gpu.instance_path, gpu.description
        ))),
    }
}

#[cfg(windows)]
mod native {
    use super::{Adapter, Error, Result};
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMDEVICENAME, D3DKMTCloseAdapter,
        D3DKMTOpenAdapterFromDeviceName,
    };
    use windows_sys::Win32::Devices::{
        DeviceAndDriverInstallation::*,
        Display::GUID_DISPLAY_DEVICE_ARRIVAL,
        Properties::{DEVPKEY_Device_InstanceId, DEVPROP_TYPE_STRING},
    };

    fn interfaces() -> Result<Vec<u16>> {
        // A hotplug between the size and list calls can invalidate the size.
        loop {
            let mut len = 0;
            let class = &GUID_DISPLAY_DEVICE_ARRIVAL;
            let present = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
            let status =
                unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, class, null(), present) };
            if status != CR_SUCCESS {
                return Err(Error::Runtime(format!(
                    "enumerating GPU interfaces: CM error {status}"
                )));
            }
            let mut buf = vec![0; len as usize];
            let status = unsafe {
                CM_Get_Device_Interface_ListW(class, null(), buf.as_mut_ptr(), len, present)
            };
            match status {
                CR_SUCCESS => return Ok(buf),
                CR_BUFFER_SMALL => continue,
                _ => {
                    return Err(Error::Runtime(format!(
                        "reading GPU interfaces: CM error {status}"
                    )));
                }
            }
        }
    }

    fn property(device: u32, key: u32) -> Option<String> {
        let mut bytes = 0;
        let status = unsafe {
            CM_Get_DevNode_Registry_PropertyW(device, key, null_mut(), null_mut(), &mut bytes, 0)
        };
        if status != CR_BUFFER_SMALL || bytes == 0 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let status = unsafe {
            CM_Get_DevNode_Registry_PropertyW(
                device,
                key,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
                0,
            )
        };
        (status == CR_SUCCESS).then(|| wide(&buf))
    }

    fn wide(buf: &[u16]) -> String {
        String::from_utf16_lossy(buf.split(|&c| c == 0).next().unwrap_or_default())
    }

    pub(super) fn adapters() -> Result<Vec<Adapter>> {
        let mut result = vec![];
        // PnP names identify the real device, including on hosts where several indirect
        // display adapters report the rendering GPU's name through DXGI.
        for path in interfaces()?
            .split_inclusive(|&c| c == 0)
            .filter(|s| s.len() > 1)
        {
            let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
            let mut bytes = std::mem::size_of_val(&id) as u32;
            let mut kind = 0;
            let status = unsafe {
                CM_Get_Device_Interface_PropertyW(
                    path.as_ptr(),
                    &DEVPKEY_Device_InstanceId,
                    &mut kind,
                    id.as_mut_ptr().cast(),
                    &mut bytes,
                    0,
                )
            };
            if status != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
                continue;
            }
            let mut node = 0;
            let description = if unsafe { CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) }
                == CR_SUCCESS
            {
                property(node, CM_DRP_FRIENDLYNAME).or_else(|| property(node, CM_DRP_DEVICEDESC))
            } else {
                None
            };
            result.push(Adapter {
                instance_path: wide(&id),
                description: description.unwrap_or_default(),
                interface: path.to_vec(),
            });
        }
        Ok(result)
    }

    pub(super) fn luid(interface: &[u16]) -> Result<u64> {
        let mut open = D3DKMT_OPENADAPTERFROMDEVICENAME {
            pDeviceName: interface.as_ptr(),
            hAdapter: 0,
            AdapterLuid: windows_sys::Win32::Foundation::LUID {
                LowPart: 0,
                HighPart: 0,
            },
        };
        let status = unsafe { D3DKMTOpenAdapterFromDeviceName(&mut open) };
        if status < 0 {
            return Err(Error::Runtime(format!(
                "opening GPU OCR adapter: NTSTATUS {status:#010x}"
            )));
        }
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                hAdapter: open.hAdapter,
            })
        };
        Ok((u64::from(open.AdapterLuid.HighPart as u32) << 32)
            | u64::from(open.AdapterLuid.LowPart))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(path: &str, name: &str) -> Adapter {
        Adapter {
            instance_path: path.into(),
            description: name.into(),
            #[cfg(windows)]
            interface: Vec::new(),
        }
    }

    #[test]
    fn stable_identity_survives_reordering_and_a_driver_rename() {
        let request = GpuAdapter {
            instance_path: r"PCI\A".into(),
            description: "Old name".into(),
        };
        let mut cards = [card(r"pci\a", "New name"), card(r"pci\b", "Old name")];
        for _ in 0..2 {
            assert_eq!(select(&request, &cards).unwrap().description, "New name");
            cards.reverse();
        }
    }

    #[test]
    fn name_fallback_requires_a_single_match() {
        let mut cards = vec![card("A", "Radeon")];
        let mut request = GpuAdapter {
            instance_path: "former path".into(),
            description: "RADEON".into(),
        };
        assert_eq!(select(&request, &cards).unwrap().instance_path, "A");
        request.instance_path.clear();
        assert_eq!(select(&request, &cards).unwrap().instance_path, "A");
        cards.push(card("B", "Radeon"));
        assert!(select(&request, &cards).is_err());
        request.description = "absent".into();
        assert!(select(&request, &cards).is_err());
        request.description.clear();
        request.instance_path = "missing".into();
        assert!(select(&request, &cards).is_err());
    }

    #[test]
    fn older_core_never_receives_a_luid() {
        assert!(
            core_selector(&GpuAdapter::default(), "v6.16.0")
                .unwrap_err()
                .to_string()
                .contains("6.16.1")
        );
    }
}
