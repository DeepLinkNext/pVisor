//! Private host environment parsing; no execution resources live here.

#[cfg(unix)]
pub(crate) mod fs {
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::thread;

    use crate::devices::virtio::fs::write_buffer::WriteBufferOptions;

    pub(crate) const WORKERS: &str = "PVISOR_VM_FS_WORKERS";
    pub(crate) const QUEUE_HANDOFF: &str = "PVISOR_VM_FS_QUEUE_HANDOFF";
    pub(crate) const ADAPTIVE_METADATA: &str = "PVISOR_VM_FS_ADAPTIVE_METADATA";
    pub(crate) const CACHE_EXPERIMENT: &str = "PVISOR_VM_CACHE_EXPERIMENT";
    pub(crate) const GUEST_CACHE: &str = "PVISOR_VM_GUEST_CACHE";
    pub(crate) const HOST_WRITEBACK: &str = "PVISOR_VM_FS_HOST_WRITEBACK";
    pub(crate) const HOST_WRITEBACK_CONFIG: &str = "PVISOR_VM_FS_HOST_WRITEBACK_CONFIG";
    pub(crate) const DIRECTORY_CACHE_CAPACITY: &str = "PVISOR_VM_FS_DIRECTORY_CACHE_CAPACITY";
    pub(crate) const EXCLUSIVE_UPPER_ABSENCE_CACHE: &str =
        "PVISOR_VM_FS_EXCLUSIVE_UPPER_ABSENCE_CACHE";
    pub(crate) const READONLY_FLUSH_ELISION: &str = "PVISOR_VM_FS_READONLY_FLUSH_ELISION";
    pub(crate) const LOWER_DATA_CACHE: &str = "PVISOR_VM_FS_LOWER_DATA_CACHE";
    pub(crate) const NEGATIVE_ENTRY_CACHE: &str = "PVISOR_VM_FS_NEGATIVE_ENTRY_CACHE";
    pub(crate) const WRITEBACK: &str = "PVISOR_VM_FS_WRITEBACK";
    pub(crate) const SHARED_OPEN_QUALIFICATION: &str = "PVISOR_VM_FS_SHARED_OPEN_QUALIFICATION";
    pub(crate) const DIRECTORY_NAMES_CACHE: &str = "PVISOR_VM_FS_DIRECTORY_NAMES_CACHE";
    pub(crate) const PREPARED_COPY_UP: &str = "PVISOR_VM_FS_PREPARED_COPY_UP";
    pub(crate) const DELTA_PERCENT: &str = "PVISOR_VM_FS_DELTA_PERCENT";
    pub(crate) const OBJECT_READ_BARRIERS: &str = "PVISOR_VM_FS_OBJECT_READ_BARRIERS";
    pub(crate) const LOGICAL_DIRECTORY_CACHE: &str = "PVISOR_VM_FS_LOGICAL_DIRECTORY_CACHE";
    pub(crate) const LOGICAL_DATA_CACHE: &str = "PVISOR_VM_FS_LOGICAL_DATA_CACHE";
    pub(crate) const DEFAULT_DIRECTORY_CACHE_CAPACITY: usize = 256;
    pub(crate) const MAX_DIRECTORY_CACHE_CAPACITY: usize = 4096;

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub(crate) enum QueueHandoff {
        Off,
        Auto,
        Forced,
    }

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

    // Firmware experiments have their own frozen A/B protocols. RNGK derives
    // the corresponding choices from the attachment instead.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CachePolicy {
        Native,
        NativeSnapshot,
        Firmware {
            root_data: bool,
            physical_data: bool,
            logical_data: bool,
            directory_names: bool,
            logical_directory: bool,
            readonly_flush: bool,
        },
    }

    /// Captured once before publishing any device. Shared-open errors are deferred
    /// until overlay construction; other backends do not consume that setting.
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
        pub(crate) directory_cache_capacity: usize,
        pub(crate) exclusive_upper_absence_cache: bool,
        pub(crate) negative_entry_cache: bool,
        pub(crate) prepared_copy_up: bool,
        pub(crate) delta_percent: u8,
        pub(crate) object_read_barriers: bool,
        pub(crate) writeback: Option<String>,
        pub(crate) shared_open: io::Result<bool>,
    }

    impl FsProfile {
        pub(crate) fn native(&self) -> bool {
            !matches!(self.cache, CachePolicy::Firmware { .. })
        }

        pub(crate) fn for_session(mut self, snapshot: bool, vcpus: Option<u8>) -> Self {
            if !self.native() || (snapshot && vcpus != Some(1)) {
                self.queue_handoff = QueueHandoff::Off;
            }
            if snapshot && self.native() {
                self.cache = CachePolicy::NativeSnapshot;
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
                let root = get(CACHE_EXPERIMENT)
                    .map(|v| {
                        v.into_string().map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("{CACHE_EXPERIMENT} must be UTF-8"),
                            )
                        })
                    })
                    .transpose()?;
                CachePolicy::Firmware {
                    root_data: root_data_cache_enabled("/dev/root", root.as_deref())?,
                    physical_data: boolean(
                        get(LOWER_DATA_CACHE).as_deref(),
                        LOWER_DATA_CACHE,
                        false,
                    )?,
                    logical_data: boolean(
                        get(LOGICAL_DATA_CACHE).as_deref(),
                        LOGICAL_DATA_CACHE,
                        false,
                    )?,
                    directory_names: directory_names_cache_enabled(
                        get(DIRECTORY_NAMES_CACHE).as_deref(),
                    )?,
                    logical_directory: logical_directory_cache_enabled(
                        get(LOGICAL_DIRECTORY_CACHE).as_deref(),
                    )?,
                    readonly_flush: readonly_flush_elision_enabled(
                        get(READONLY_FLUSH_ELISION).as_deref(),
                    )?,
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
                queue_handoff: QueueHandoff::parse(get(QUEUE_HANDOFF).as_deref())?,
                adaptive_metadata: boolean(
                    get(ADAPTIVE_METADATA).as_deref(),
                    ADAPTIVE_METADATA,
                    false,
                )?,
                guest_cache: guest_cache_enabled(get(GUEST_CACHE).as_deref())?,
                host_writeback: host_writeback_enabled(get(HOST_WRITEBACK).as_deref())?,
                host_writeback_config: host_writeback_config(
                    get(HOST_WRITEBACK_CONFIG).as_deref(),
                )?,
                directory_cache_capacity: directory_cache_capacity(
                    get(DIRECTORY_CACHE_CAPACITY).as_deref(),
                )?,
                exclusive_upper_absence_cache: exclusive_upper_absence_cache_enabled(
                    get(EXCLUSIVE_UPPER_ABSENCE_CACHE).as_deref(),
                )?,
                negative_entry_cache: negative_entry_cache_enabled(
                    get(NEGATIVE_ENTRY_CACHE).as_deref(),
                )?,
                prepared_copy_up: prepared_copy_up_enabled(get(PREPARED_COPY_UP).as_deref())?,
                delta_percent: match get(DELTA_PERCENT) {
                    None => 0,
                    Some(raw) => raw
                        .to_str()
                        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|v| v.parse::<u8>().ok())
                        .filter(|&v| v <= 100)
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("{DELTA_PERCENT} must be an integer in 0..=100"),
                            )
                        })?,
                },
                object_read_barriers: object_read_barriers_enabled(
                    get(OBJECT_READ_BARRIERS).as_deref(),
                )?,
                // Preserve env::var(...).ok(): non-Unicode is unset, all other
                // strings (including empty/invalid) remain the explicit third state.
                writeback: get(WRITEBACK).and_then(|v| v.into_string().ok()),
                shared_open: shared_open_qualification_enabled(
                    get(SHARED_OPEN_QUALIFICATION).as_deref(),
                )
                .map(|enabled| enabled && cfg!(target_os = "linux")),
            })
        }
    }

    pub(crate) fn root_data_cache_enabled(tag: &str, setting: Option<&str>) -> io::Result<bool> {
        match setting {
            None | Some("root-data") => Ok(tag == "/dev/root"),
            Some("off") => Ok(false),
            Some(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{CACHE_EXPERIMENT} supports root-data or off; metadata and no-open modes are not integrated"
                ),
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

    macro_rules! boolean_parser {
        ($function:ident, $name:ident, $default:expr) => {
            pub(crate) fn $function(setting: Option<&std::ffi::OsStr>) -> io::Result<bool> {
                boolean(setting, $name, $default)
            }
        };
    }
    boolean_parser!(guest_cache_enabled, GUEST_CACHE, true);
    boolean_parser!(host_writeback_enabled, HOST_WRITEBACK, false);
    boolean_parser!(
        exclusive_upper_absence_cache_enabled,
        EXCLUSIVE_UPPER_ABSENCE_CACHE,
        false
    );
    boolean_parser!(
        readonly_flush_elision_enabled,
        READONLY_FLUSH_ELISION,
        false
    );
    boolean_parser!(negative_entry_cache_enabled, NEGATIVE_ENTRY_CACHE, false);
    boolean_parser!(directory_names_cache_enabled, DIRECTORY_NAMES_CACHE, false);
    boolean_parser!(prepared_copy_up_enabled, PREPARED_COPY_UP, false);
    boolean_parser!(object_read_barriers_enabled, OBJECT_READ_BARRIERS, false);
    boolean_parser!(
        logical_directory_cache_enabled,
        LOGICAL_DIRECTORY_CACHE,
        false
    );
    boolean_parser!(
        shared_open_qualification_enabled,
        SHARED_OPEN_QUALIFICATION,
        false
    );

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

    pub(crate) fn directory_cache_capacity(setting: Option<&std::ffi::OsStr>) -> io::Result<usize> {
        let Some(setting) = setting else {
            return Ok(DEFAULT_DIRECTORY_CACHE_CAPACITY);
        };
        setting
            .to_str()
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|capacity| (1..=MAX_DIRECTORY_CACHE_CAPACITY).contains(capacity))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "{DIRECTORY_CACHE_CAPACITY} must be an ASCII decimal integer from 1 to 4096"
                    ),
                )
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[rstest::rstest]
        #[case::unset(None, Some(0))]
        #[case::disabled(Some("0"), Some(0))]
        #[case::first(Some("1"), Some(1))]
        #[case::full(Some("100"), Some(100))]
        #[case::overflow(Some("101"), None)]
        #[case::signed(Some("+5"), None)]
        #[case::empty(Some(""), None)]
        fn image_delta_percent(#[case] raw: Option<&str>, #[case] expected: Option<u8>) {
            let profile = FsProfile::parse_for_guest(false, |key| {
                raw.filter(|_| key == DELTA_PERCENT).map(Into::into)
            });
            assert_eq!(profile.ok().map(|p| p.delta_percent), expected);
        }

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
                assert!(!matches!(
                    key,
                    CACHE_EXPERIMENT
                        | LOWER_DATA_CACHE
                        | LOGICAL_DATA_CACHE
                        | DIRECTORY_NAMES_CACHE
                        | LOGICAL_DIRECTORY_CACHE
                        | READONLY_FLUSH_ELISION
                ));
                None
            })
            .unwrap()
            .for_session(snapshot, Some(cpus));
            assert_eq!(profile.cache, cache);
            assert_eq!(profile.queue_handoff, handoff);
            assert!(!profile.negative_entry_cache && !profile.exclusive_upper_absence_cache);
        }

        #[rstest::rstest]
        #[case::linux(false)]
        #[case::native(true)]
        fn negotiated_features_are_not_environment_inputs(#[case] native: bool) {
            let retired = [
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
