//! Check the trusted local supervisor before embedding it as Linux PID 1.
use object::elf;
use object::read::elf::{Dyn, FileHeader, ProgramHeader};
use object::LittleEndian;

pub(crate) fn validate(bytes: &[u8], arch: &str) -> Result<(), &'static str> {
    let machine = match arch {
        "x86_64" => elf::EM_X86_64,
        "aarch64" => elf::EM_AARCH64,
        _ => return Err("unsupported guest architecture"),
    };
    let header = elf::FileHeader64::<LittleEndian>::parse(bytes).map_err(|_| "expected ELF64")?;
    let endian = header.endian().map_err(|_| "expected little-endian ELF")?;
    if header.e_machine(endian) != machine {
        return Err("ELF architecture does not match the VM");
    }
    if !matches!(header.e_type(endian), elf::ET_EXEC | elf::ET_DYN) {
        return Err("expected an executable or static PIE");
    }
    let entry = header.e_entry(endian);
    let mut executable_entry = false;
    for segment in header
        .program_headers(endian, bytes)
        .map_err(|_| "invalid ELF program headers")?
    {
        match segment.p_type(endian) {
            elf::PT_INTERP => return Err("guest init requires an ELF interpreter"),
            elf::PT_DYNAMIC => {
                // Static PIEs can carry relocations but cannot require shared libraries.
                let dynamic = segment
                    .dynamic(endian, bytes)
                    .map_err(|_| "invalid ELF dynamic data")?;
                if dynamic
                    .into_iter()
                    .flatten()
                    .any(|item| item.tag(endian) == elf::DT_NEEDED)
                {
                    return Err("guest init requires a shared library");
                }
            }
            elf::PT_LOAD => {
                let data = segment
                    .data(endian, bytes)
                    .map_err(|_| "truncated ELF segment")?;
                if segment.p_filesz(endian) > segment.p_memsz(endian) {
                    return Err("invalid ELF load size");
                }
                executable_entry |= segment.p_flags(endian) & elf::PF_X != 0
                    && entry
                        .checked_sub(segment.p_vaddr(endian))
                        .is_some_and(|offset| offset < data.len() as u64);
            }
            _ => {}
        }
    }
    if entry == 0 || !executable_entry {
        return Err("missing executable ELF entry point");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const INIT: &[u8] = include_bytes!(env!("PVISOR_GUEST_BINARY"));
    const ARCH: &str = std::env::consts::ARCH;

    #[test]
    fn accepts_the_embedded_supervisor_only_for_its_guest_architecture() {
        validate(INIT, ARCH).unwrap();
        let other = if ARCH == "x86_64" {
            "aarch64"
        } else {
            "x86_64"
        };
        assert_eq!(
            validate(INIT, other),
            Err("ELF architecture does not match the VM")
        );
    }

    #[rstest]
    #[case::empty(&[])]
    #[case::truncated_header(&INIT[..63])]
    #[case::missing_segments(&INIT[..64])]
    #[case::truncated_load(&INIT[..INIT.len() / 2])]
    fn rejects_incomplete_images(#[case] bytes: &[u8]) {
        assert!(validate(bytes, ARCH).is_err());
    }

    #[test]
    fn rejects_interpreters_and_shared_libraries_even_for_static_pie() {
        let header = elf::FileHeader64::<LittleEndian>::parse(INIT).unwrap();
        let phoff = header.e_phoff(LittleEndian) as usize;
        let mut image = INIT.to_vec();
        image[phoff..phoff + 4].copy_from_slice(&elf::PT_INTERP.to_le_bytes());
        assert_eq!(
            validate(&image, ARCH),
            Err("guest init requires an ELF interpreter")
        );

        // Point a dynamic segment at a synthetic DT_NEEDED entry.
        image[phoff..phoff + 4].copy_from_slice(&elf::PT_DYNAMIC.to_le_bytes());
        image[phoff + 8..phoff + 16].copy_from_slice(&(INIT.len() as u64).to_le_bytes());
        image[phoff + 32..phoff + 40].copy_from_slice(&16u64.to_le_bytes());
        image.extend_from_slice(&elf::DT_NEEDED.to_le_bytes());
        image.extend_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            validate(&image, ARCH),
            Err("guest init requires a shared library")
        );
    }
}
