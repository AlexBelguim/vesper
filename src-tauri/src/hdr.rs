use serde::Serialize;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HdrStatus {
    pub supported: bool,
    pub enabled: bool,
    pub managed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ManagedDisplay {
    adapter_low: u32,
    adapter_high: i32,
    target_id: u32,
}

pub struct HdrController {
    managed: Mutex<Option<ManagedDisplay>>,
}

impl HdrController {
    pub fn new() -> Self {
        Self {
            managed: Mutex::new(None),
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{HdrController, HdrStatus, ManagedDisplay};
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use windows::Win32::Devices::Display::{
        DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
        QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    };
    use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LUID};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    };

    fn utf16_z_slice(buf: &[u16]) -> &[u16] {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        &buf[..len]
    }

    fn find_window_target(hwnd_raw: isize) -> Result<(LUID, u32), String> {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };

        let mut mi: MONITORINFOEXW = unsafe { zeroed() };
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let got_mon = unsafe { GetMonitorInfoW(hmon, (&mut mi.monitorInfo) as *mut MONITORINFO) };
        let mon_device = if got_mon.as_bool() {
            Some(utf16_z_slice(&mi.szDevice).to_vec())
        } else {
            None
        };

        let mut path_count: u32 = 0;
        let mut mode_count: u32 = 0;
        let err = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if err != ERROR_SUCCESS {
            return Err(format!("GetDisplayConfigBufferSizes failed: {err:?}"));
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let err = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(format!("QueryDisplayConfig failed: {err:?}"));
        }

        let active_paths = &paths[..path_count as usize];
        if let Some(target_dev) = mon_device {
            for path in active_paths {
                let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    viewGdiDeviceName: [0; 32],
                };
                let status = unsafe { DisplayConfigGetDeviceInfo(&mut src_name.header) };
                if status == 0 && utf16_z_slice(&src_name.viewGdiDeviceName) == target_dev.as_slice() {
                    return Ok((path.targetInfo.adapterId, path.targetInfo.id));
                }
            }
        }

        active_paths
            .first()
            .map(|p| (p.targetInfo.adapterId, p.targetInfo.id))
            .ok_or_else(|| "No active display paths found".to_string())
    }

    fn query_advanced_color(adapter_id: LUID, target_id: u32) -> Result<(bool, bool), String> {
        let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            ..Default::default()
        };
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
        if status != 0 {
            return Err(format!("DisplayConfigGetDeviceInfo failed: {status}"));
        }
        let val = unsafe { info.Anonymous.value };
        let supported = (val & 1) != 0;
        let enabled = (val & 2) != 0;
        Ok((supported, enabled))
    }

    fn set_advanced_color(adapter_id: LUID, target_id: u32, enable: bool) -> Result<(), String> {
        let mut packet = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
                size: size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            ..Default::default()
        };
        packet.Anonymous.value = if enable { 1 } else { 0 };
        let status = unsafe { DisplayConfigSetDeviceInfo(&packet.header) };
        if status != 0 {
            return Err(format!("DisplayConfigSetDeviceInfo failed: {status}"));
        }
        Ok(())
    }

    impl HdrController {
        pub fn get_status(&self, hwnd_raw: isize) -> HdrStatus {
            let Ok((adapter_id, target_id)) = find_window_target(hwnd_raw) else {
                return HdrStatus {
                    supported: false,
                    enabled: false,
                    managed: false,
                };
            };
            let Ok((supported, enabled)) = query_advanced_color(adapter_id, target_id) else {
                return HdrStatus {
                    supported: false,
                    enabled: false,
                    managed: false,
                };
            };
            let guard = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            let managed = *guard
                == Some(ManagedDisplay {
                    adapter_low: adapter_id.LowPart,
                    adapter_high: adapter_id.HighPart,
                    target_id,
                });
            HdrStatus {
                supported,
                enabled,
                managed,
            }
        }

        pub fn set_hdr(&self, hwnd_raw: isize, enable: bool) -> Result<HdrStatus, String> {
            let mut guard = self.managed.lock().unwrap_or_else(|e| e.into_inner());

            if enable {
                let (adapter_id, target_id) = find_window_target(hwnd_raw)?;
                let target_key = ManagedDisplay {
                    adapter_low: adapter_id.LowPart,
                    adapter_high: adapter_id.HighPart,
                    target_id,
                };

                if let Some(prev) = *guard {
                    if prev != target_key {
                        let _ = set_advanced_color(
                            LUID {
                                LowPart: prev.adapter_low,
                                HighPart: prev.adapter_high,
                            },
                            prev.target_id,
                            false,
                        );
                        *guard = None;
                    }
                }

                let (supported, currently_enabled) = query_advanced_color(adapter_id, target_id)?;
                if !supported {
                    return Ok(HdrStatus {
                        supported: false,
                        enabled: false,
                        managed: false,
                    });
                }
                if currently_enabled {
                    let is_ours = *guard == Some(target_key);
                    return Ok(HdrStatus {
                        supported: true,
                        enabled: true,
                        managed: is_ours,
                    });
                }

                set_advanced_color(adapter_id, target_id, true)?;
                *guard = Some(target_key);
                return Ok(HdrStatus {
                    supported: true,
                    enabled: true,
                    managed: true,
                });
            }

            if let Some(prev) = guard.take() {
                let _ = set_advanced_color(
                    LUID {
                        LowPart: prev.adapter_low,
                        HighPart: prev.adapter_high,
                    },
                    prev.target_id,
                    false,
                );
            }

            if let Ok((adapter_id, target_id)) = find_window_target(hwnd_raw) {
                if let Ok((supported, enabled)) = query_advanced_color(adapter_id, target_id) {
                    return Ok(HdrStatus {
                        supported,
                        enabled,
                        managed: false,
                    });
                }
            }

            Ok(HdrStatus {
                supported: false,
                enabled: false,
                managed: false,
            })
        }

        pub fn restore(&self) {
            let mut guard = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.take() {
                let _ = set_advanced_color(
                    LUID {
                        LowPart: prev.adapter_low,
                        HighPart: prev.adapter_high,
                    },
                    prev.target_id,
                    false,
                );
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::{HdrController, HdrStatus};

    impl HdrController {
        pub fn get_status(&self, _hwnd_raw: isize) -> HdrStatus {
            HdrStatus {
                supported: false,
                enabled: false,
                managed: false,
            }
        }

        pub fn set_hdr(&self, _hwnd_raw: isize, _enable: bool) -> Result<HdrStatus, String> {
            Ok(HdrStatus {
                supported: false,
                enabled: false,
                managed: false,
            })
        }

        pub fn restore(&self) {}
    }
}
