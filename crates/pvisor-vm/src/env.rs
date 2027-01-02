//! Private host environment parsing; no execution resources live here.

#[cfg(unix)]
pub(crate) mod fs {
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::thread;

    use crate::devices::virtio::fs::write_buffer::WriteBufferOptions;

    pub(crate) const WORKERS: &str = "PVISOR_VM_FS_WORKERS";
    pub(crate) const HOST_WRITEBACK: &str = "PVISOR_VM_FS_HOST_WRITEBACK";
    pub(crate) const HOST_WRITEBACK_CONFIG: &str = "PVISOR_VM_FS_HOST_WRITEBACK_CONFIG";
    pub(crate) const WRITEBACK: &str = "PVISOR_VM_FS_WRITEBACK";

    // Hardware probes compare negotiated features on the same guest.
    #[cfg(any(test, feature = "test_utils"))]
    pub(crate) const QUEUE_HANDOFF: &str = "PVISOR_VM_FS_QUEUE_HANDOFF";
    #[cfg(any(test, feature = "test_utils"))]
    pub(crate) const ADAPTIVE_METADATA: &str = "PVISOR_VM_FS_ADAPTIVE_METADATA";
    #[cfg(any(test, feature = "test_utils"))]
    pub(crate) const GUEST_CACHE: &str = "PVISOR_VM_GUEST_CACHE";
    #[cfg(any(test, feature = "test_utils"))]
    pub(crate) const LOGICAL_DIRECTORY_CACHE: &str = "PVISOR_VM_FS_LOGICAL_DIRECTORY_CACHE";

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub(crate) enum QueueHandoff {
        Off,
        Auto,
        Forced,
    }

    #[cfg(any(test, feature = "test_utils"))]
    impl QueueHandoff {
        fn parse(setting: Option<&std::ffi::OsStr>) -> io::Result<Self> {
            match setting.map(OsStrExt::as_bytes) {
                None | Some(b"1") => Ok(Self::Forced),
                Some(b"auto") => Ok(Self::Auto),
                Some(b"0") => Ok(Self::Off),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{QUEUE_HANDOFF} must be auto, 0 or 1"),
                )),
            }
        }
    }

    #[cfg(feature = "test_utils")]
    #[derive(Clone, Copy)]
    pub(crate) enum TestDevice {
        Current,
        StandardIrq,
        WorkerOnly,
        NoBatch,
        NoDirEof,
        NoReadIndex,
        NoPrivateData,
        NoDataObjects,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CachePolicy {
        Native,
        NativeSnapshot,
        Firmware {
            logical_directory: bool,
            readonly_flush: bool,
        },
    }

    /// Captured once before publishing any device.
    pub(crate) struct FsProfile {
        #[cfg(feature = "test_utils")]
        pub(crate) test_device: TestDevice,
        pub(crate) cache: CachePolicy,
        pub(crate) trace_root: bool,
        pub(crate) workers: usize,
        pub(crate) queue_handoff: QueueHandoff,
        pub(crate) adaptive_metadata: bool,
        pub(crate) guest_cache: bool,
        pub(crate) host_writeback: bool,
        pub(crate) host_writeback_config: HostWritebackConfig,
        pub(crate) writeback: Option<bool>,
    }

    impl FsProfile {
        pub(crate) fn native(&self) -> bool {
            !matches!(self.cache, CachePolicy::Firmware { .. })
        }

        pub(crate) fn for_session(
            mut self,
            snapshot: bool,
            vcpus: Option<u8>,
            local_flush: bool,
        ) -> Self {
            if !self.native() || (snapshot && vcpus != Some(1)) {
                self.queue_handoff = QueueHandoff::Off;
            }
            if snapshot && self.native() {
                self.cache = CachePolicy::NativeSnapshot;
            }
            if let CachePolicy::Firmware { readonly_flush, .. } = &mut self.cache {
                *readonly_flush = local_flush && !snapshot;
            }
            self
        }

        pub(crate) fn from_env(rust_native_guest: bool) -> io::Result<Self> {
            Self::parse_for_guest(rust_native_guest, |key| std::env::var_os(key))
        }

        #[cfg(test)]
        pub(crate) fn parse(
            get: impl FnMut(&str) -> Option<std::ffi::OsString>,
        ) -> io::Result<Self> {
            Self::parse_for_guest(false, get)
        }

        pub(crate) fn parse_for_guest(
            rust_native_guest: bool,
            mut get: impl FnMut(&str) -> Option<std::ffi::OsString>,
        ) -> io::Result<Self> {
            let workers = get(WORKERS)
                .and_then(|v| v.into_string().ok())
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|v| (1..=8).contains(v))
                .unwrap_or_else(|| thread::available_parallelism().map_or(1, |n| n.get().min(4)));
            let cache = if rust_native_guest {
                CachePolicy::Native
            } else {
                CachePolicy::Firmware {
                    #[cfg(any(test, feature = "test_utils"))]
                    logical_directory: boolean(
                        get(LOGICAL_DIRECTORY_CACHE).as_deref(),
                        LOGICAL_DIRECTORY_CACHE,
                        false,
                    )?,
                    #[cfg(not(any(test, feature = "test_utils")))]
                    logical_directory: false,
                    readonly_flush: false,
                }
            };
            Ok(Self {
                #[cfg(feature = "test_utils")]
                test_device: match get("PVISOR_TEST_FS_DEVICE")
                    .as_deref()
                    .map(OsStrExt::as_bytes)
                {
                    None => TestDevice::Current,
                    Some(b"standard-irq") => TestDevice::StandardIrq,
                    Some(b"worker-only") => TestDevice::WorkerOnly,
                    Some(b"no-batch") => TestDevice::NoBatch,
                    Some(b"no-dir-eof") => TestDevice::NoDirEof,
                    Some(b"no-readindex") => TestDevice::NoReadIndex,
                    Some(b"no-private-data") => TestDevice::NoPrivateData,
                    Some(b"no-data-objects") => TestDevice::NoDataObjects,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "unknown PVISOR_TEST_FS_DEVICE",
                        ));
                    }
                },
                cache,
                trace_root: rust_native_guest
                    && get("PVISOR_RNGK_FS_TRACE").is_some_and(|v| v == "1"),
                workers,
                #[cfg(any(test, feature = "test_utils"))]
                queue_handoff: QueueHandoff::parse(get(QUEUE_HANDOFF).as_deref())?,
                #[cfg(not(any(test, feature = "test_utils")))]
                queue_handoff: QueueHandoff::Forced,
                #[cfg(any(test, feature = "test_utils"))]
                adaptive_metadata: boolean(
                    get(ADAPTIVE_METADATA).as_deref(),
                    ADAPTIVE_METADATA,
                    false,
                )?,
                #[cfg(not(any(test, feature = "test_utils")))]
                adaptive_metadata: false,
                #[cfg(any(test, feature = "test_utils"))]
                guest_cache: boolean(get(GUEST_CACHE).as_deref(), GUEST_CACHE, true)?,
                #[cfg(not(any(test, feature = "test_utils")))]
                guest_cache: true,
                host_writeback: host_writeback_enabled(get(HOST_WRITEBACK).as_deref())?,
                host_writeback_config: host_writeback_config(
                    get(HOST_WRITEBACK_CONFIG).as_deref(),
                )?,
                writeback: get(WRITEBACK).as_deref().map(guest_writeback).transpose()?,
            })
        }
    }

    pub(crate) fn guest_writeback(value: &std::ffi::OsStr) -> io::Result<bool> {
        match value.as_bytes() {
            b"0" | b"false" | b"off" => Ok(false),
            b"1" | b"true" | b"on" => Ok(true),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{WRITEBACK} must be 0/1, false/true or off/on"),
            )),
        }
    }

    fn boolean(setting: Option<&std::ffi::OsStr>, name: &str, default: bool) -> io::Result<bool> {
        match setting {
            None => Ok(default),
            Some(value) if value == "0" => Ok(false),
            Some(value) if value == "1" => Ok(true),
            Some(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} must be 0 or 1"),
            )),
        }
    }

    pub(crate) fn host_writeback_enabled(setting: Option<&std::ffi::OsStr>) -> io::Result<bool> {
        boolean(setting, HOST_WRITEBACK, false)
    }

    /// Private engineering values; never serialized into snapshots.
    #[derive(Debug, serde::Deserialize)]
    #[serde(default, deny_unknown_fields)]
    pub(crate) struct HostWritebackConfig {
        capacity_mib: usize,
        tasks: usize,
        batch_kib: usize,
        chunks: usize,
        delay_us: u64,
    }

    impl Default for HostWritebackConfig {
        fn default() -> Self {
            Self {
                capacity_mib: 64,
                tasks: 1024,
                batch_kib: 1024,
                chunks: 64,
                delay_us: 10_000,
            }
        }
    }

    impl HostWritebackConfig {
        pub(crate) fn options(&self) -> io::Result<WriteBufferOptions> {
            let invalid =
                || io::Error::new(io::ErrorKind::InvalidInput, "host writeback size overflow");
            let options = WriteBufferOptions {
                budget_bytes: self
                    .capacity_mib
                    .checked_mul(1024 * 1024)
                    .ok_or_else(invalid)?,
                max_tasks: self.tasks,
                batch_bytes: self.batch_kib.checked_mul(1024).ok_or_else(invalid)?,
                max_chunks: self.chunks,
                max_delay: std::time::Duration::from_micros(self.delay_us),
                object_barriers: false,
            };
            options.validate()?;
            Ok(options)
        }
    }

    pub(crate) fn host_writeback_config(
        setting: Option<&std::ffi::OsStr>,
    ) -> io::Result<HostWritebackConfig> {
        let config = match setting {
            None => HostWritebackConfig::default(),
            Some(value) => {
                let invalid = |error| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{HOST_WRITEBACK_CONFIG}: {error}"),
                    )
                };
                let parsed: serde_json::Value =
                    serde_json::from_slice(value.as_bytes()).map_err(invalid)?;
                if !parsed.is_object() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{HOST_WRITEBACK_CONFIG} must be a JSON object"),
                    ));
                }
                // Decode original bytes so duplicate fields are rejected.
                serde_json::from_slice(value.as_bytes()).map_err(invalid)?
            }
        };
        config.options()?;
        Ok(config)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[rstest::rstest]
        #[case::fresh(false, 4, CachePolicy::Native, QueueHandoff::Forced)]
        #[case::single_snapshot(true, 1, CachePolicy::NativeSnapshot, QueueHandoff::Forced)]
        #[case::smp_snapshot(true, 2, CachePolicy::NativeSnapshot, QueueHandoff::Off)]
        fn native_cache_selection_is_not_a_flag_matrix(
            #[case] snapshot: bool,
            #[case] cpus: u8,
            #[case] cache: CachePolicy,
            #[case] handoff: QueueHandoff,
        ) {
            let profile = FsProfile::parse_for_guest(true, |key| {
                assert_ne!(key, LOGICAL_DIRECTORY_CACHE);
                None
            })
            .unwrap()
            .for_session(snapshot, Some(cpus), false);
            assert_eq!(profile.cache, cache);
            assert_eq!(profile.queue_handoff, handoff);
        }

        #[rstest::rstest]
        #[case::ordinary(false, false, false, false)]
        #[case::prepared(false, false, true, true)]
        #[case::snapshot(false, true, true, false)]
        #[case::rngk(true, false, true, false)]
        fn local_flush_requires_fresh_firmware_and_a_request(
            #[case] native: bool,
            #[case] snapshot: bool,
            #[case] requested: bool,
            #[case] expected: bool,
        ) {
            let profile = FsProfile::parse_for_guest(native, |_| None)
                .unwrap()
                .for_session(snapshot, Some(1), requested);
            assert_eq!(
                matches!(
                    profile.cache,
                    CachePolicy::Firmware {
                        readonly_flush: true,
                        ..
                    }
                ),
                expected
            );
        }

        #[rstest::rstest]
        #[case::linux(false)]
        #[case::native(true)]
        fn negotiated_features_are_not_environment_inputs(#[case] native: bool) {
            let retired = [
                "PVISOR_VM_FS_READONLY_FLUSH_ELISION",
                "PVISOR_VM_CACHE_EXPERIMENT",
                "PVISOR_VM_FS_LOWER_DATA_CACHE",
                "PVISOR_VM_FS_LOGICAL_DATA_CACHE",
                "PVISOR_VM_FS_DIRECTORY_NAMES_CACHE",
                "PVISOR_VM_FS_NEGATIVE_ENTRY_CACHE",
                "PVISOR_VM_FS_EXCLUSIVE_UPPER_ABSENCE_CACHE",
                "PVISOR_VM_FS_PREPARED_COPY_UP",
                "PVISOR_VM_FS_DELTA_PERCENT",
                "PVISOR_VM_FS_OBJECT_READ_BARRIERS",
                "PVISOR_VM_FS_SHARED_OPEN_QUALIFICATION",
                "PVISOR_VM_FS_INLINE_METADATA",
                "PVISOR_VM_FS_IRQ_READ_ACK",
                "PVISOR_VM_FS_PRIVATE_DATA",
                "PVISOR_VM_FS_RNGK_READINDEX",
                "PVISOR_VM_FS_IMAGE_BATCH_READ",
                "PVISOR_VM_FS_IMAGE_DIR_EOF",
            ];
            FsProfile::parse_for_guest(native, |key| {
                assert!(!retired.contains(&key), "unexpected selector: {key}");
                #[cfg(not(feature = "test_utils"))]
                assert_ne!(key, "PVISOR_TEST_FS_DEVICE");
                None
            })
            .unwrap();
        }
    }
}
