/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `Mach-O` related functions.

use crate::abi::{CallFromHost, GuestFunction};
use crate::dyld::{export_c_func, FunctionExports};
use crate::libc::string::strcmp;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr, SafeRead};
use crate::Environment;
use std::collections::HashMap;

// --- ДОБАВЛЯЕМ СТРУКТУРЫ И КОНСТАНТЫ ДЛЯ host_info ---
const HOST_BASIC_INFO: i32 = 1;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct host_basic_info {
    max_cpus: i32,
    avail_cpus: i32,
    memory_size: u32,
    cpu_type: i32,
    cpu_subtype: i32,
    cpu_threadtype: i32,
    physical_cpu: i32,
    physical_cpu_max: i32,
    logical_cpu: i32,
    logical_cpu_max: i32,
    max_mem: u64,
}
unsafe impl SafeRead for host_basic_info {}

fn host_info(
    env: &mut Environment,
    _host: i32,
    flavor: i32,
    info_out: MutPtr<i32>,
    info_cnt: MutPtr<u32>,
) -> i32 {
    match flavor {
        HOST_BASIC_INFO => {
            let mut info = host_basic_info::default();

            // Эмулируем железо iPad/iPhone
            info.max_cpus = 1;
            info.avail_cpus = 1;
            info.physical_cpu = 1;
            info.logical_cpu = 1;

            // CPU_TYPE_ARM = 12, CPU_SUBTYPE_ARM_V7 = 9
            info.cpu_type = 12;
            info.cpu_subtype = 9;

            // 256MB RAM (безопасное значение для старых игр)
            let mem_bytes = 256 * 1024 * 1024;
            info.memory_size = mem_bytes as u32;
            info.max_mem = mem_bytes as u64;

            let struct_size = (std::mem::size_of::<host_basic_info>() / 4) as u32;
            let provided_cnt = env.mem.read(info_cnt);

            if provided_cnt < struct_size {
                return 4; // KERN_INVALID_ARGUMENT
            }

            env.mem.write(info_out.cast(), info);
            env.mem.write(info_cnt, struct_size);

            0 // KERN_SUCCESS
        }
        _ => {
            // Если запрашивают другой flavor, просто рапортуем об успехе без
            // паники
            0
        }
    }
}
// -----------------------------------------------------

fn get_end(env: &mut Environment) -> u32 {
    // Assume app binary is the first.
    // From https://www.manpagez.com/man/3/get_end/
    // `In a Mach-O file <...> get_end returns the first address after
    // the last segment in the executable`
    // It was confirmed on a real device with the TestApp binary.
    env.bins[0].last_segment_end
}

fn get_etext(env: &mut Environment) -> u32 {
    // Assume app binary is the first.
    let app_sections = &env.bins[0].sections;
    assert_eq!(
        app_sections
            .iter()
            .filter(|s| s.name.to_uppercase() == "__TEXT")
            .count(),
        1
    );
    let text_section = app_sections
        .iter()
        .find(|s| s.name.to_uppercase() == "__TEXT")
        .unwrap();
    text_section.next_section_addr()
}

/// Returns the named section's contents at its loaded address. Apple's
/// implementation leaves `size` untouched when the section is absent.
/// https://github.com/apple-oss-distributions/cctools/blob/cctools-973.0.1/libmacho/getsecbyname.c
fn getsectiondata(
    env: &mut Environment,
    header: ConstVoidPtr,
    segment_name: ConstPtr<u8>,
    section_name: ConstPtr<u8>,
    size: MutPtr<u32>,
) -> MutPtr<u8> {
    if segment_name.is_null() || section_name.is_null() {
        return Ptr::null();
    }
    let Some(slide) = image_slide(env, header) else {
        return Ptr::null();
    };
    let segment = env.mem.cstr_at(segment_name);
    let section = env.mem.cstr_at(section_name);
    let Some((_, addr, len)) = find_section(
        env,
        header,
        &segment[..segment.len().min(16)],
        &section[..section.len().min(16)],
        false,
    ) else {
        return Ptr::null();
    };
    if !size.is_null() {
        env.mem.write(size, len as u32);
    }
    Ptr::from_bits((addr as u32).wrapping_add(slide))
}

// --- dyld API functions ---

/// The main executable's Mach-O header, also exposed by crt_externs.h.
/// https://github.com/apple-oss-distributions/Libc/blob/Libc-997.90.3/sys/crt_externs.c
fn _NSGetMachExecuteHeader(env: &mut Environment) -> ConstVoidPtr {
    Ptr::from_bits(_dyld_get_image_header(env, 0))
}

#[derive(Clone, Copy)]
pub(super) struct ImageInfo {
    pub(super) name: ConstPtr<u8>,
    pub(super) header: u32,
    slide: u32,
}

// Keep the executable and guest images at their existing indices. Host
// images have stable addresses and only append when dlopen loads another.
// https://github.com/apple-oss-distributions/dyld/blob/dyld-210.2.3/src/dyldAPIs.cpp
fn images(env: &mut Environment) -> &[ImageInfo] {
    let images = env.libc_state.mach_o.images.get_or_insert_with(|| {
        env.bins
            .iter()
            .map(|bin| ImageInfo {
                name: env
                    .mem
                    .alloc_and_write_cstr(bin.loaded_path.as_bytes())
                    .cast_const(),
                header: bin.text_base,
                slide: bin.slide,
            })
            .collect()
    });
    let host_count = images.len() - env.bins.len();
    for host in &env.dyld.host_images.loaded[host_count..] {
        images.push(ImageInfo {
            name: host.name,
            header: host.header,
            slide: 0,
        });
    }
    images
}

fn image_slide(env: &mut Environment, header: ConstVoidPtr) -> Option<u32> {
    images(env)
        .iter()
        .find(|image| image.header == header.to_bits())
        .map(|image| image.slide)
}

pub(super) fn image_containing_address(
    env: &mut Environment,
    address: u32,
) -> Option<(usize, ImageInfo)> {
    let index = env
        .bins
        .iter()
        .position(|image| image.mapped_segments.iter().any(|r| r.contains(&address)))
        .or_else(|| {
            env.dyld
                .host_images
                .loaded
                .iter()
                .position(|image| address.wrapping_sub(image.header) < image.size)
                .map(|i| env.bins.len() + i)
        })?;
    Some((index, images(env)[index]))
}

fn _dyld_image_count(env: &mut Environment) -> u32 {
    images(env).len() as u32
}

fn _dyld_get_image_header(env: &mut Environment, index: u32) -> u32 {
    images(env).get(index as usize).map_or(0, |i| i.header)
}

fn _dyld_get_image_name(env: &mut Environment, index: u32) -> ConstPtr<u8> {
    images(env).get(index as usize).map_or(Ptr::null(), |i| i.name)
}

fn _dyld_get_image_vmaddr_slide(env: &mut Environment, index: u32) -> u32 {
    images(env).get(index as usize).map_or(0, |i| i.slide)
}

/// `void _dyld_register_func_for_add_image(void (*func)(const struct mach_header *mh, intptr_t vmaddr_slide))`
///
/// Per Apple's [dyld(3) manpage](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/dyld.3.html):
///
/// > The `_dyld_register_func_for_add_image` function registers the
/// > specified function to be called when a new image is added (a
/// > bundle or a dynamic shared library) to the program. When this
/// > function is first called, it is called once for each image that
/// > is currently part of the program.
fn _dyld_register_func_for_add_image(env: &mut Environment, func: GuestFunction) {
    if func.to_ptr().is_null() {
        log!("Warning: _dyld_register_func_for_add_image(NULL) — ignored");
        return;
    }
    // The callback can itself query dyld, so release the borrow first.
    let current = images(env).to_vec();
    env.libc_state.mach_o.add_callbacks.push(func);
    for image in current {
        let _: () = func.call_from_host(env, (image.header, image.slide));
    }
}

/// Snapshot both lists before a guest callback can open another library.
pub(super) fn notify_host_images(env: &mut Environment, old_count: usize) {
    if env.libc_state.mach_o.add_callbacks.is_empty()
        || old_count == env.dyld.host_images.loaded.len()
    {
        return;
    }
    let callbacks = env.libc_state.mach_o.add_callbacks.clone();
    let start = env.bins.len() + old_count;
    for image in images(env)[start..].to_vec() {
        for func in &callbacks {
            let _: () = func.call_from_host(env, (image.header, image.slide));
        }
    }
}

/// `void _dyld_register_func_for_remove_image(void (*func)(const struct mach_header *mh, intptr_t vmaddr_slide))`
///
/// Per Apple's [dyld(3) manpage](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/dyld.3.html):
///
/// > Functions registered with `_dyld_register_func_for_remove_image()`
/// > are called after any terminators in an image are run and before
/// > the image is un-memory-mapped.
///
/// touchHLE never unloads images — `dlclose` is a no-op in our runtime
/// — so the callback would never fire. We accept the registration so
/// that calling code does not treat the call as a failure, but the
/// callback is intentionally never invoked.
fn _dyld_register_func_for_remove_image(_env: &mut Environment, func: GuestFunction) {
    log_dbg!(
        "_dyld_register_func_for_remove_image({:?}): accepted; image removal never fires in touchHLE",
        func
    );
}

// MARK: - Mach-O section lookup (mach-o/getsect.h)

/// `const struct section *getsectbynamefromheader(const struct mach_header *mhp, const char *segname, const char *sectname)`
///
/// Apple's implementation returns a pointer to the matching `struct section`
/// inside the image's own load commands, so callers can read its `addr` and
/// `size`. We walk the guest's copy of those load commands the same way
/// (see `getsectbynamefromheader` in Apple's `dyld`), which is also why the
/// result must point into guest memory rather than be a fresh structure.
/// Crashlytics 3.8.6 (Blockheads 2019) calls this for every loaded image
/// during its binary-image scan; the call reached an unresolved stub, which
/// aborted the app.
fn getsectbynamefromheader(
    env: &mut Environment,
    mhp: ConstPtr<u8>,
    segname: ConstPtr<u8>,
    sectname: ConstPtr<u8>,
) -> ConstPtr<u8> {
    if mhp.is_null() || segname.is_null() || sectname.is_null() {
        return Ptr::null();
    }
    // `sizeofcmds` bounds the load commands that follow the header; the bytes
    // are in the image's guest memory, at the address the caller passed.
    let sizeofcmds = env.mem.read((mhp + MACH_HEADER_SIZEOFCMDS_OFFSET).cast::<u32>());
    let cmds_len = sizeofcmds.min(MAX_LOAD_COMMANDS_BYTES);
    let header = env
        .mem
        .bytes_at(mhp, SIZEOF_MACH_HEADER + cmds_len);
    let segname_bytes = env.mem.bytes_at(segname, NAME_FIELD_LEN);
    let sectname_bytes = env.mem.bytes_at(sectname, NAME_FIELD_LEN);
    match find_section_offset(header, segname_bytes, sectname_bytes) {
        Some(offset) => mhp + offset,
        None => Ptr::null(),
    }
}

fn getsectbynamefromheader_64(
    env: &mut Environment,
    mhp: ConstPtr<u8>,
    segname: ConstPtr<u8>,
    sectname: ConstPtr<u8>,
) -> ConstPtr<u8> {
    if mhp.is_null() || segname.is_null() || sectname.is_null() {
        return Ptr::null();
    }
    let sizeofcmds = env.mem.read((mhp + MACH_HEADER_64_SIZEOFCMDS_OFFSET).cast::<u32>());
    let cmds_len = sizeofcmds.min(MAX_LOAD_COMMANDS_BYTES);
    let header = env.mem.bytes_at(mhp, SIZEOF_MACH_HEADER_64 + cmds_len);
    let segname_bytes = env.mem.bytes_at(segname, NAME_FIELD_LEN);
    let sectname_bytes = env.mem.bytes_at(sectname, NAME_FIELD_LEN);
    match find_section_offset_64(header, segname_bytes, sectname_bytes) {
        Some(offset) => mhp + offset,
        None => Ptr::null(),
    }
}

// `struct mach_header` (32-bit) and `struct section`, `<mach-o/loader.h>`.
const SIZEOF_MACH_HEADER: u32 = 28;
const MACH_HEADER_NCMDS_OFFSET: u32 = 16;
const MACH_HEADER_SIZEOFCMDS_OFFSET: u32 = 20;
const SIZEOF_SEGMENT_COMMAND: u32 = 56;
const SEGMENT_COMMAND_NSECTS_OFFSET: u32 = 48;
const SIZEOF_SECTION: u32 = 68;
const SECTION_SEGNAME_OFFSET: u32 = 16;
const NAME_FIELD_LEN: u32 = 16;
const LC_SEGMENT: u32 = 0x1;
const SIZEOF_MACH_HEADER_64: u32 = 32;
const MACH_HEADER_64_NCMDS_OFFSET: u32 = 16;
const MACH_HEADER_64_SIZEOFCMDS_OFFSET: u32 = 20;
const SIZEOF_SEGMENT_COMMAND_64: u32 = 72;
const SEGMENT_COMMAND_64_NSECTS_OFFSET: u32 = 64;
const SIZEOF_SECTION_64: u32 = 80;
const SECTION_64_SEGNAME_OFFSET: u32 = 16;
const LC_SEGMENT_64: u32 = 0x19;
/// A corrupt header must not make us read the whole guest address space.
const MAX_LOAD_COMMANDS_BYTES: u32 = 4 * 1024 * 1024;

/// Offset of the `struct section` matching `segname`/`sectname` within a
/// mach_header and its load commands, if there is one.
fn find_section_offset(header: &[u8], segname: &[u8], sectname: &[u8]) -> Option<u32> {
    // `strncmp` semantics on the fixed-size name fields: at most 16 bytes,
    // stopping at the NUL terminator.
    fn name_matches(field: &[u8], wanted: &[u8]) -> bool {
        for i in 0..NAME_FIELD_LEN as usize {
            let a = field[i];
            if a != wanted[i] {
                return false;
            }
            if a == 0 {
                return true;
            }
        }
        true
    }
    fn u32_at(bytes: &[u8], offset: u32) -> Option<u32> {
        let end = offset as usize + 4;
        let field = bytes.get(offset as usize..end)?;
        Some(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
    }

    let ncmds = u32_at(header, MACH_HEADER_NCMDS_OFFSET)?;
    let mut cmd = SIZEOF_MACH_HEADER;
    let commands_end = SIZEOF_MACH_HEADER.checked_add(u32_at(header, MACH_HEADER_SIZEOFCMDS_OFFSET)?)?;
    if commands_end as usize > header.len() {
        return None;
    }
    for _ in 0..ncmds {
        let cmd_id = u32_at(header, cmd)?;
        let cmdsize = u32_at(header, cmd.checked_add(4)?)?;
        if cmdsize < 8 {
            return None;
        }
        let cmd_end = cmd.checked_add(cmdsize)?;
        if cmd_end > commands_end {
            return None;
        }
        if cmd_id == LC_SEGMENT {
            if cmdsize < SIZEOF_SEGMENT_COMMAND {
                return None;
            }
            let nsects = u32_at(header, cmd + SEGMENT_COMMAND_NSECTS_OFFSET)?;
            let sections_size = nsects.checked_mul(SIZEOF_SECTION)?;
            let sections_end = cmd
                .checked_add(SIZEOF_SEGMENT_COMMAND)?
                .checked_add(sections_size)?;
            if sections_end > cmd_end {
                return None;
            }
            for i in 0..nsects {
                let section = cmd
                    .checked_add(SIZEOF_SEGMENT_COMMAND)?
                    .checked_add(i.checked_mul(SIZEOF_SECTION)?)?;
                let section_end = section.checked_add(SIZEOF_SECTION)?;
                if section_end > cmd_end {
                    return None;
                }
                let section_bytes = header.get(section as usize..section_end as usize)?;
                let segname_field = &section_bytes[SECTION_SEGNAME_OFFSET as usize..];
                if name_matches(segname_field, segname) && name_matches(section_bytes, sectname) {
                    return Some(section);
                }
            }
        }
        cmd = cmd_end;
    }
    None
}

fn find_section_offset_64(header: &[u8], segname: &[u8], sectname: &[u8]) -> Option<u32> {
    fn u32_at(bytes: &[u8], offset: u32) -> Option<u32> {
        let field = bytes.get(offset as usize..offset as usize + 4)?;
        Some(u32::from_le_bytes(field.try_into().ok()?))
    }

    let ncmds = u32_at(header, MACH_HEADER_64_NCMDS_OFFSET)?;
    let mut cmd = SIZEOF_MACH_HEADER_64;
    let commands_end = cmd.checked_add(u32_at(header, MACH_HEADER_64_SIZEOFCMDS_OFFSET)?)?;
    if commands_end as usize > header.len() {
        return None;
    }
    for _ in 0..ncmds {
        let cmd_id = u32_at(header, cmd)?;
        let cmdsize = u32_at(header, cmd.checked_add(4)?)?;
        if cmdsize < 8 {
            return None;
        }
        let cmd_end = cmd.checked_add(cmdsize)?;
        if cmd_end > commands_end {
            return None;
        }
        if cmd_id == LC_SEGMENT_64 {
            if cmdsize < SIZEOF_SEGMENT_COMMAND_64 {
                return None;
            }
            let nsects = u32_at(header, cmd.checked_add(SEGMENT_COMMAND_64_NSECTS_OFFSET)?)?;
            let sections_size = nsects.checked_mul(SIZEOF_SECTION_64)?;
            let sections_end = cmd
                .checked_add(SIZEOF_SEGMENT_COMMAND_64)?
                .checked_add(sections_size)?;
            if sections_end > cmd_end {
                return None;
            }
            for i in 0..nsects {
                let section = cmd
                    .checked_add(SIZEOF_SEGMENT_COMMAND_64)?
                    .checked_add(i.checked_mul(SIZEOF_SECTION_64)?)?;
                let section_end = section.checked_add(SIZEOF_SECTION_64)?;
                if section_end > cmd_end {
                    return None;
                }
                let bytes = header.get(section as usize..section_end as usize)?;
                let section_name = &bytes[..NAME_FIELD_LEN as usize];
                let segment_name = &bytes[SECTION_64_SEGNAME_OFFSET as usize..];
                if fixed_name_matches(section_name, sectname)
                    && fixed_name_matches(segment_name, segname)
                {
                    return Some(section);
                }
            }
        }
        cmd = cmd_end;
    }
    None
}

fn fixed_name_matches(field: &[u8], wanted: &[u8]) -> bool {
    for i in 0..NAME_FIELD_LEN as usize {
        let Some(&a) = field.get(i) else { return false };
        let Some(&b) = wanted.get(i) else { return false };
        if a != b {
            return false;
        }
        if a == 0 {
            return true;
        }
    }
    true
}

// MARK: - NX architecture info (mach-o/arch.h)
//
// `NXArchInfo` is the C-level descriptor used by `NXGetArchInfoFromCpuType`,
// `NXGetArchInfoFromName`, `NXGetLocalArchInfo`, and `NXGetAllArchInfos`. The
// table here mirrors Apple's `/usr/share/file/magic`-style listing — every
// CPU type / subtype pair iOS apps are likely to query (ARM family, i386,
// x86_64, ARM64, PowerPC) has an entry, and unknown subtypes fall back to
// the architecture's `ALL` row.

/// `NXByteOrder` — value reported in `NXArchInfo::byteorder`.
const NX_UNKNOWN_BYTE_ORDER: u32 = 0;
const NX_LITTLE_ENDIAN: u32 = 1;
const NX_BIG_ENDIAN: u32 = 2;

// `cpu_type_t` constants are 32-bit signed (the high bit is set for 64-bit
// variants on real hardware, e.g. `CPU_ARCH_ABI64`). Values from
// `<mach/machine.h>`.
const CPU_ARCH_ABI64: i32 = 0x0100_0000_u32 as i32;
const CPU_TYPE_ANY: i32 = -1;
const CPU_TYPE_VAX: i32 = 1;
const CPU_TYPE_MC680X0: i32 = 6;
const CPU_TYPE_X86: i32 = 7;
const CPU_TYPE_I386: i32 = CPU_TYPE_X86;
const CPU_TYPE_X86_64: i32 = CPU_TYPE_X86 | CPU_ARCH_ABI64;
const CPU_TYPE_HPPA: i32 = 11;
const CPU_TYPE_ARM: i32 = 12;
const CPU_TYPE_ARM64: i32 = CPU_TYPE_ARM | CPU_ARCH_ABI64;
const CPU_TYPE_MC88000: i32 = 13;
const CPU_TYPE_SPARC: i32 = 14;
const CPU_TYPE_POWERPC: i32 = 18;
const CPU_TYPE_POWERPC64: i32 = CPU_TYPE_POWERPC | CPU_ARCH_ABI64;

// `cpu_subtype_t` values used by the entries below. We only define the
// constants we actually reference.
const CPU_SUBTYPE_MULTIPLE: i32 = -1;
const CPU_SUBTYPE_LITTLE_ENDIAN: i32 = 0;
const CPU_SUBTYPE_BIG_ENDIAN: i32 = 1;

const CPU_SUBTYPE_X86_ALL: i32 = 3;
const CPU_SUBTYPE_X86_64_ALL: i32 = 3;
const CPU_SUBTYPE_X86_64_H: i32 = 8;
const CPU_SUBTYPE_I386_486: i32 = 4;
const CPU_SUBTYPE_I486_SX: i32 = 4 + 128;
const CPU_SUBTYPE_PENT: i32 = 5;
const CPU_SUBTYPE_PENTPRO: i32 = 22;
const CPU_SUBTYPE_PENTII_M3: i32 = 54;
const CPU_SUBTYPE_PENTII_M5: i32 = 86;

const CPU_SUBTYPE_ARM_ALL: i32 = 0;
const CPU_SUBTYPE_ARM_V4T: i32 = 5;
const CPU_SUBTYPE_ARM_V6: i32 = 6;
const CPU_SUBTYPE_ARM_V5TEJ: i32 = 7;
const CPU_SUBTYPE_ARM_XSCALE: i32 = 8;
const CPU_SUBTYPE_ARM_V7: i32 = 9;
const CPU_SUBTYPE_ARM_V7F: i32 = 10;
const CPU_SUBTYPE_ARM_V7S: i32 = 11;
const CPU_SUBTYPE_ARM_V7K: i32 = 12;
const CPU_SUBTYPE_ARM_V6M: i32 = 14;
const CPU_SUBTYPE_ARM_V7M: i32 = 15;
const CPU_SUBTYPE_ARM_V7EM: i32 = 16;
const CPU_SUBTYPE_ARM_V8: i32 = 13;

const CPU_SUBTYPE_ARM64_ALL: i32 = 0;
const CPU_SUBTYPE_ARM64_V8: i32 = 1;
const CPU_SUBTYPE_ARM64E: i32 = 2;

const CPU_SUBTYPE_POWERPC_ALL: i32 = 0;
const CPU_SUBTYPE_POWERPC_601: i32 = 1;
const CPU_SUBTYPE_POWERPC_602: i32 = 2;
const CPU_SUBTYPE_POWERPC_603: i32 = 3;
const CPU_SUBTYPE_POWERPC_603E: i32 = 4;
const CPU_SUBTYPE_POWERPC_603EV: i32 = 5;
const CPU_SUBTYPE_POWERPC_604: i32 = 6;
const CPU_SUBTYPE_POWERPC_604E: i32 = 7;
const CPU_SUBTYPE_POWERPC_750: i32 = 9;
const CPU_SUBTYPE_POWERPC_7400: i32 = 10;
const CPU_SUBTYPE_POWERPC_7450: i32 = 11;
const CPU_SUBTYPE_POWERPC_970: i32 = 100;

/// In-process layout of `NXArchInfo`. All pointer fields are 32-bit guest
/// pointers and `byteorder` is an `int` (4 bytes), so the struct is exactly
/// 20 bytes wide on 32-bit iOS.
#[repr(C, packed)]
#[derive(Copy, Clone)]
struct NXArchInfoGuest {
    name: ConstPtr<u8>,
    cputype: i32,
    cpusubtype: i32,
    byteorder: u32,
    description: ConstPtr<u8>,
}
unsafe impl SafeRead for NXArchInfoGuest {}

/// Compile-time descriptor for an `NXArchInfo` entry, prior to allocation
/// in guest memory.
struct NXArchInfoEntry {
    name: &'static str,
    cputype: i32,
    cpusubtype: i32,
    byteorder: u32,
    description: &'static str,
}

/// Table of every architecture iOS apps are likely to query.
///
/// Order matches Apple's `/usr/share/man/man3/NXGetAllArchInfos.3` listing:
/// the "ALL" / "generic" entry for an architecture must come first so that
/// `NXGetArchInfoFromCpuType(cputype, CPU_SUBTYPE_ANY)` and lookups for an
/// unknown subtype fall back to the right canonical entry.
const NX_ARCH_INFOS: &[NXArchInfoEntry] = &[
    // "Any" / hppa / m88k entries from Apple's table.
    NXArchInfoEntry {
        name: "hppa",
        cputype: CPU_TYPE_HPPA,
        cpusubtype: 0,
        byteorder: NX_BIG_ENDIAN,
        description: "HP-PA",
    },
    NXArchInfoEntry {
        name: "sparc",
        cputype: CPU_TYPE_SPARC,
        cpusubtype: 0,
        byteorder: NX_BIG_ENDIAN,
        description: "SPARC",
    },
    NXArchInfoEntry {
        name: "m68k",
        cputype: CPU_TYPE_MC680X0,
        cpusubtype: 1,
        byteorder: NX_BIG_ENDIAN,
        description: "Motorola 68K",
    },
    NXArchInfoEntry {
        name: "m88k",
        cputype: CPU_TYPE_MC88000,
        cpusubtype: 0,
        byteorder: NX_BIG_ENDIAN,
        description: "Motorola 88K",
    },
    // i386 family.
    NXArchInfoEntry {
        name: "i386",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_X86_ALL,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel 80x86",
    },
    NXArchInfoEntry {
        name: "i486",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_I386_486,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel 80486",
    },
    NXArchInfoEntry {
        name: "i486SX",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_I486_SX,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel 80486SX",
    },
    NXArchInfoEntry {
        name: "pentium",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_PENT,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel Pentium",
    },
    NXArchInfoEntry {
        name: "pentpro",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_PENTPRO,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel Pentium Pro",
    },
    NXArchInfoEntry {
        name: "pentIIm3",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_PENTII_M3,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel Pentium II (Model 3)",
    },
    NXArchInfoEntry {
        name: "pentIIm5",
        cputype: CPU_TYPE_I386,
        cpusubtype: CPU_SUBTYPE_PENTII_M5,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel Pentium II (Model 5)",
    },
    // x86_64 family.
    NXArchInfoEntry {
        name: "x86_64",
        cputype: CPU_TYPE_X86_64,
        cpusubtype: CPU_SUBTYPE_X86_64_ALL,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel x86-64",
    },
    NXArchInfoEntry {
        name: "x86_64h",
        cputype: CPU_TYPE_X86_64,
        cpusubtype: CPU_SUBTYPE_X86_64_H,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Intel x86-64h Haswell",
    },
    // PowerPC family (kept for old binaries / tools that still query it).
    NXArchInfoEntry {
        name: "ppc",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_ALL,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC",
    },
    NXArchInfoEntry {
        name: "ppc601",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_601,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 601",
    },
    NXArchInfoEntry {
        name: "ppc602",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_602,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 602",
    },
    NXArchInfoEntry {
        name: "ppc603",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_603,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 603",
    },
    NXArchInfoEntry {
        name: "ppc603e",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_603E,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 603e",
    },
    NXArchInfoEntry {
        name: "ppc603ev",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_603EV,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 603ev",
    },
    NXArchInfoEntry {
        name: "ppc604",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_604,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 604",
    },
    NXArchInfoEntry {
        name: "ppc604e",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_604E,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 604e",
    },
    NXArchInfoEntry {
        name: "ppc750",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_750,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 750",
    },
    NXArchInfoEntry {
        name: "ppc7400",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_7400,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 7400",
    },
    NXArchInfoEntry {
        name: "ppc7450",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_7450,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 7450",
    },
    NXArchInfoEntry {
        name: "ppc970",
        cputype: CPU_TYPE_POWERPC,
        cpusubtype: CPU_SUBTYPE_POWERPC_970,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 970",
    },
    NXArchInfoEntry {
        name: "ppc64",
        cputype: CPU_TYPE_POWERPC64,
        cpusubtype: CPU_SUBTYPE_POWERPC_ALL,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 64-bit",
    },
    NXArchInfoEntry {
        name: "ppc970-64",
        cputype: CPU_TYPE_POWERPC64,
        cpusubtype: CPU_SUBTYPE_POWERPC_970,
        byteorder: NX_BIG_ENDIAN,
        description: "PowerPC 970 64-bit",
    },
    // ARM family — the one touchHLE actually emulates.
    NXArchInfoEntry {
        name: "arm",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_ALL,
        byteorder: NX_LITTLE_ENDIAN,
        description: "ARM",
    },
    NXArchInfoEntry {
        name: "armv4t",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V4T,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v4t",
    },
    NXArchInfoEntry {
        name: "armv5",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V5TEJ,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v5",
    },
    NXArchInfoEntry {
        name: "xscale",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_XSCALE,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm xscale",
    },
    NXArchInfoEntry {
        name: "armv6",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V6,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v6",
    },
    NXArchInfoEntry {
        name: "armv6m",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V6M,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v6m",
    },
    NXArchInfoEntry {
        name: "armv7",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7",
    },
    NXArchInfoEntry {
        name: "armv7f",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7F,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7f",
    },
    NXArchInfoEntry {
        name: "armv7s",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7S,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7s",
    },
    NXArchInfoEntry {
        name: "armv7k",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7K,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7k",
    },
    NXArchInfoEntry {
        name: "armv7m",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7M,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7m",
    },
    NXArchInfoEntry {
        name: "armv7em",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V7EM,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v7em",
    },
    NXArchInfoEntry {
        name: "armv8",
        cputype: CPU_TYPE_ARM,
        cpusubtype: CPU_SUBTYPE_ARM_V8,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm v8",
    },
    NXArchInfoEntry {
        name: "arm64",
        cputype: CPU_TYPE_ARM64,
        cpusubtype: CPU_SUBTYPE_ARM64_ALL,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm64",
    },
    NXArchInfoEntry {
        name: "arm64v8",
        cputype: CPU_TYPE_ARM64,
        cpusubtype: CPU_SUBTYPE_ARM64_V8,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm64 v8",
    },
    NXArchInfoEntry {
        name: "arm64e",
        cputype: CPU_TYPE_ARM64,
        cpusubtype: CPU_SUBTYPE_ARM64E,
        byteorder: NX_LITTLE_ENDIAN,
        description: "arm64e",
    },
    // VAX / Little / Big / Multiple stand-ins from the Darwin sources.
    NXArchInfoEntry {
        name: "vax",
        cputype: CPU_TYPE_VAX,
        cpusubtype: 0,
        byteorder: NX_LITTLE_ENDIAN,
        description: "VAX",
    },
    NXArchInfoEntry {
        name: "little",
        cputype: CPU_TYPE_ANY,
        cpusubtype: CPU_SUBTYPE_LITTLE_ENDIAN,
        byteorder: NX_LITTLE_ENDIAN,
        description: "Little Endian",
    },
    NXArchInfoEntry {
        name: "big",
        cputype: CPU_TYPE_ANY,
        cpusubtype: CPU_SUBTYPE_BIG_ENDIAN,
        byteorder: NX_BIG_ENDIAN,
        description: "Big Endian",
    },
    NXArchInfoEntry {
        name: "any",
        cputype: CPU_TYPE_ANY,
        cpusubtype: CPU_SUBTYPE_MULTIPLE,
        byteorder: NX_UNKNOWN_BYTE_ORDER,
        description: "Architecture Independent",
    },
];

#[derive(Default)]
pub struct State {
    images: Option<Vec<ImageInfo>>,
    add_callbacks: Vec<GuestFunction>,
    /// Cache of `(cputype, cpusubtype)` → guest pointer to an `NXArchInfoGuest`.
    ///
    /// Each entry is allocated lazily and lives for the duration of the
    /// process so callers can safely hold onto the returned `const`
    /// pointers (and string pointers reachable through them) indefinitely,
    /// matching Apple's contract that `NXGetArchInfoFromCpuType` returns a
    /// static, never-freed pointer.
    arch_infos: HashMap<(i32, i32), MutPtr<NXArchInfoGuest>>,
    /// Cache of C-string allocations for `name` / `description`. Keyed by
    /// the `&'static str` itself so a string shared between entries is only
    /// allocated in guest memory once.
    arch_strings: HashMap<&'static str, ConstPtr<u8>>,
    /// Guest pointer to the `NULL`-terminated array returned by
    /// `NXGetAllArchInfos`. Built on first use.
    arch_info_list: Option<ConstPtr<NXArchInfoGuest>>,
}

/// Allocates a guest copy of `s` and caches the pointer in [`State::arch_strings`].
fn intern_string(env: &mut Environment, s: &'static str) -> ConstPtr<u8> {
    if let Some(&cached) = env.libc_state.mach_o.arch_strings.get(s) {
        return cached;
    }
    let bytes = s.as_bytes();
    let len = bytes.len() as GuestUSize + 1;
    let ptr: MutPtr<u8> = env.mem.alloc(len).cast();
    let dst = env.mem.bytes_at_mut(ptr, len);
    dst[..bytes.len()].copy_from_slice(bytes);
    dst[bytes.len()] = 0;
    let const_ptr = ptr.cast_const();
    env.libc_state.mach_o.arch_strings.insert(s, const_ptr);
    const_ptr
}

/// Allocates a guest copy of the [`NXArchInfoEntry`] at `idx` (and caches it
/// in [`State::arch_infos`]). The returned pointer never changes for the
/// lifetime of the process.
fn intern_arch_info(
    env: &mut Environment,
    entry: &'static NXArchInfoEntry,
) -> MutPtr<NXArchInfoGuest> {
    let key = (entry.cputype, entry.cpusubtype);
    if let Some(&cached) = env.libc_state.mach_o.arch_infos.get(&key) {
        return cached;
    }
    let name = intern_string(env, entry.name);
    let description = intern_string(env, entry.description);
    let info = NXArchInfoGuest {
        name,
        cputype: entry.cputype,
        cpusubtype: entry.cpusubtype,
        byteorder: entry.byteorder,
        description,
    };
    let ptr: MutPtr<NXArchInfoGuest> = env.mem.alloc_and_write(info);
    env.libc_state.mach_o.arch_infos.insert(key, ptr);
    ptr
}

/// Picks the best [`NXArchInfoEntry`] for `(cputype, cpusubtype)`. A perfect
/// match wins; otherwise we fall back to the architecture's "ALL" entry, and
/// finally to `None` if the `cputype` itself is unknown.
fn find_arch_entry(cputype: i32, cpusubtype: i32) -> Option<&'static NXArchInfoEntry> {
    // Apple masks off the CPU_SUBTYPE_MASK feature bits (high byte) before
    // matching; mirror that so e.g. `CPU_SUBTYPE_ARM_V7 | CPU_SUBTYPE_LIB64`
    // still resolves to armv7.
    const CPU_SUBTYPE_MASK: i32 = 0x00ff_ffff;
    let masked_sub = cpusubtype & CPU_SUBTYPE_MASK;
    let mut all_for_cputype: Option<&'static NXArchInfoEntry> = None;
    for entry in NX_ARCH_INFOS {
        if entry.cputype != cputype {
            continue;
        }
        if entry.cpusubtype == masked_sub {
            return Some(entry);
        }
        // First "ALL" entry encountered for the architecture wins.
        if all_for_cputype.is_none()
            && (entry.cpusubtype == 0 // ARM_ALL / PPC_ALL / ARM64_ALL
                || entry.cpusubtype == CPU_SUBTYPE_X86_ALL)
        {
            all_for_cputype = Some(entry);
        }
    }
    all_for_cputype
}

/// `const NXArchInfo *NXGetArchInfoFromCpuType(cpu_type_t cputype, cpu_subtype_t cpusubtype);`
///
/// Returns a stable pointer to an `NXArchInfo` describing the given CPU.
/// `cpusubtype == CPU_SUBTYPE_MULTIPLE (-1)` requests the architecture's
/// "ALL" entry; unknown subtypes also fall back to that entry, which mirrors
/// Apple's behaviour. Unknown `cputype` returns `NULL`.
fn NXGetArchInfoFromCpuType(
    env: &mut Environment,
    cputype: i32,
    cpusubtype: i32,
) -> ConstPtr<NXArchInfoGuest> {
    let Some(entry) = find_arch_entry(cputype, cpusubtype) else {
        log!(
            "NXGetArchInfoFromCpuType: no entry for cputype={:#x} cpusubtype={:#x}, returning NULL",
            cputype,
            cpusubtype
        );
        return Ptr::null();
    };
    intern_arch_info(env, entry).cast_const()
}

/// `const NXArchInfo *NXGetArchInfoFromName(const char *name);`
fn NXGetArchInfoFromName(env: &mut Environment, name: ConstPtr<u8>) -> ConstPtr<NXArchInfoGuest> {
    if name.is_null() {
        return Ptr::null();
    }
    let mut best: Option<&'static NXArchInfoEntry> = None;
    for entry in NX_ARCH_INFOS {
        let candidate = intern_string(env, entry.name);
        // Compare in guest memory so that subtle encoding differences (NULs,
        // etc.) match `strcmp` semantics rather than Rust string equality.
        if strcmp(env, name, candidate) == 0 {
            best = Some(entry);
            break;
        }
    }
    match best {
        Some(entry) => intern_arch_info(env, entry).cast_const(),
        None => Ptr::null(),
    }
}

/// `const NXArchInfo *NXGetLocalArchInfo(void);`
///
/// touchHLE emulates an ARMv7 CPU, so we return the `armv7` entry.
fn NXGetLocalArchInfo(env: &mut Environment) -> ConstPtr<NXArchInfoGuest> {
    NXGetArchInfoFromCpuType(env, CPU_TYPE_ARM, CPU_SUBTYPE_ARM_V7)
}

/// `const NXArchInfo *NXGetAllArchInfos(void);`
///
/// Returns a pointer to a contiguous, NULL-terminated array of all known
/// architectures. The array is built on first use and never freed (matching
/// Apple's contract).
fn NXGetAllArchInfos(env: &mut Environment) -> ConstPtr<NXArchInfoGuest> {
    if let Some(cached) = env.libc_state.mach_o.arch_info_list {
        return cached;
    }
    // Allocate room for every entry plus a final all-zero terminator.
    let count = NX_ARCH_INFOS.len() as GuestUSize;
    let stride = std::mem::size_of::<NXArchInfoGuest>() as GuestUSize;
    let total = stride.checked_mul(count + 1).unwrap();
    let base: MutPtr<NXArchInfoGuest> = env.mem.alloc(total).cast();
    for (i, entry) in NX_ARCH_INFOS.iter().enumerate() {
        let name = intern_string(env, entry.name);
        let description = intern_string(env, entry.description);
        let info = NXArchInfoGuest {
            name,
            cputype: entry.cputype,
            cpusubtype: entry.cpusubtype,
            byteorder: entry.byteorder,
            description,
        };
        env.mem.write(base + (i as GuestUSize), info);
    }
    // NULL terminator: all-zero entry signals end of list, matching what
    // `cctools` ships in `/usr/lib/libmacho.dylib`.
    let terminator = NXArchInfoGuest {
        name: Ptr::null(),
        cputype: 0,
        cpusubtype: 0,
        byteorder: NX_UNKNOWN_BYTE_ORDER,
        description: Ptr::null(),
    };
    env.mem.write(base + count, terminator);
    let const_ptr = base.cast_const();
    env.libc_state.mach_o.arch_info_list = Some(const_ptr);
    const_ptr
}

// =========================================================================
// MARK: - getsectdatafromheader
const MACH_HEADER_SIZE: u32 = 28;
const SEGMENT_COMMAND_SIZE: u32 = 56;
const SECTION_SIZE: u32 = 68;

fn guest_name_matches(env: &Environment, ptr: MutPtr<u8>, wanted: &[u8]) -> bool {
    if wanted.len() > 16 {
        return false;
    }
    let bytes = env.mem.bytes_at(ptr.cast_const(), 16);
    &bytes[..wanted.len()] == wanted && bytes[wanted.len()..].iter().all(|&b| b == 0)
}

fn read_u32(env: &Environment, addr: u32) -> u32 {
    let ptr: ConstPtr<u32> = Ptr::from_bits(addr);
    env.mem.read(ptr)
}

/// https://github.com/apple-oss-distributions/cctools/blob/main/libmacho/getsecbyname.c
fn getsegmentdata(
    env: &mut Environment,
    header: ConstVoidPtr,
    name: ConstPtr<u8>,
    size_out: MutPtr<u32>,
) -> MutPtr<u8> {
    if name.is_null() {
        return Ptr::null();
    }
    let Some(slide) = image_slide(env, header) else {
        return Ptr::null();
    };
    let name = env.mem.cstr_at(name);
    let wanted = &name[..name.len().min(16)];
    let addr = header.to_bits();
    let mut cursor = addr + MACH_HEADER_SIZE;
    let end = cursor.saturating_add(read_u32(env, addr + 20));
    for _ in 0..read_u32(env, addr + 16) {
        if end.saturating_sub(cursor) < 8 {
            break;
        }
        let cmd = read_u32(env, cursor);
        let cmdsize = read_u32(env, cursor + 4);
        if cmdsize < 8 || cmdsize > end - cursor {
            break;
        }
        if cmd == LC_SEGMENT && cmdsize >= SEGMENT_COMMAND_SIZE {
            let segment_name = Ptr::from_bits(cursor + 8);
            if guest_name_matches(env, segment_name, wanted) {
                let address = read_u32(env, cursor + 24).wrapping_add(slide);
                let size = read_u32(env, cursor + 28);
                if !size_out.is_null() {
                    env.mem.write(size_out, size);
                }
                return Ptr::from_bits(address);
            }
        }
        cursor += cmdsize;
    }
    Ptr::null()
}

/// Scan the requested Mach-O layout, including 64-bit images inspected by
/// 32-bit callers. Keep file addresses wide until the guest ABI boundary.
/// https://github.com/apple-oss-distributions/cctools/blob/main/libmacho/getsecbyname.c
fn find_section(
    env: &Environment,
    header: ConstVoidPtr,
    segname: &[u8],
    sectname: &[u8],
    wide: bool,
) -> Option<(MutPtr<u8>, u64, u64)> {
    let (header_size, segment_cmd, segment_size, section_size) = if wide {
        (32, 0x19, 72, 80)
    } else {
        (MACH_HEADER_SIZE, LC_SEGMENT, SEGMENT_COMMAND_SIZE, SECTION_SIZE)
    };
    let base = header.to_bits();
    let mut cursor = base.checked_add(header_size)?;
    let end = cursor.checked_add(read_u32(env, base + 20))?;
    let field = |addr| {
        let low = u64::from(read_u32(env, addr));
        if wide {
            low | (u64::from(read_u32(env, addr + 4)) << 32)
        } else {
            low
        }
    };
    for _ in 0..read_u32(env, base + 16) {
        if end - cursor < 8 {
            return None;
        }
        let cmdsize = read_u32(env, cursor + 4);
        if cmdsize < 8 || cmdsize > end - cursor {
            return None;
        }
        if read_u32(env, cursor) == segment_cmd {
            if cmdsize < segment_size {
                return None;
            }
            let count = read_u32(env, cursor + segment_size - 8);
            if count > (cmdsize - segment_size) / section_size {
                return None;
            }
            let mut section = cursor + segment_size;
            for _ in 0..count {
                let name: MutPtr<u8> = Ptr::from_bits(section);
                if guest_name_matches(env, name, sectname)
                    && guest_name_matches(env, name + 16, segname)
                {
                    let size_offset = if wide { 40 } else { 36 };
                    return Some((name, field(section + 32), field(section + size_offset)));
                }
                section += section_size;
            }
        }
        cursor += cmdsize;
    }
    None
}

fn getsectdatafromheader(
    env: &mut Environment,
    header: ConstVoidPtr,
    segname: ConstPtr<u8>,
    sectname: ConstPtr<u8>,
    size_out: MutPtr<u32>,
) -> MutVoidPtr {
    let (data, size) = section_data(env, header, segname, sectname, false);
    if !size_out.is_null() {
        env.mem.write(size_out, size as u32);
    }
    data
}

fn getsectdatafromheader_64(
    env: &mut Environment,
    header: ConstVoidPtr,
    segname: ConstPtr<u8>,
    sectname: ConstPtr<u8>,
    size_out: MutPtr<u64>,
) -> MutVoidPtr {
    let (data, size) = section_data(env, header, segname, sectname, true);
    if !size_out.is_null() {
        env.mem.write(size_out, size);
    }
    data
}

fn section_data(
    env: &Environment,
    header: ConstVoidPtr,
    segname: ConstPtr<u8>,
    sectname: ConstPtr<u8>,
    wide: bool,
) -> (MutVoidPtr, u64) {
    if header.is_null() || segname.is_null() || sectname.is_null() {
        return (MutVoidPtr::null(), 0);
    }
    let seg = env.mem.cstr_at(segname);
    let sect = env.mem.cstr_at(sectname);
    match find_section(env, header, seg, sect, wide) {
        Some((_, addr, size)) => (MutVoidPtr::from_bits(addr as u32), size),
        None => (MutVoidPtr::null(), 0),
    }
}

/// `int NSVersionOfLinkTimeLibrary(const char *libraryName)` — version of
/// the SDK library the app was linked against. HyperHLE resolves frameworks
/// dynamically and does not record per-library link versions; 0 means
/// "unknown", which makes callers fall back to their baseline behaviour.
/// <https://developer.apple.com/documentation/system/1418187-nsversionoflinktimelibrary>
fn NSVersionOfLinkTimeLibrary(_env: &mut Environment, _library_name: ConstPtr<u8>) -> i32 {
    0
}

pub const KERNEL_FUNCTIONS: FunctionExports = &[export_c_func!(host_info(_, _, _, _))];

pub const DYLD_FUNCTIONS: FunctionExports = &[
    export_c_func!(_dyld_image_count()),
    export_c_func!(_dyld_get_image_header(_)),
    export_c_func!(_dyld_get_image_name(_)),
    export_c_func!(_dyld_get_image_vmaddr_slide(_)),
    export_c_func!(NSVersionOfLinkTimeLibrary(_)),
    export_c_func!(_dyld_register_func_for_add_image(_)),
    export_c_func!(_dyld_register_func_for_remove_image(_)),
];

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(get_end()),
    export_c_func!(get_etext()),
    export_c_func!(getsectiondata(_, _, _, _)),
    export_c_func!(getsegmentdata(_, _, _)),
    export_c_func!(_NSGetMachExecuteHeader()),
    export_c_func!(getsectbynamefromheader(_, _, _)),
    export_c_func!(getsectdatafromheader_64(_, _, _, _)),
    export_c_func!(getsectdatafromheader(_, _, _, _)),
    export_c_func!(getsectbynamefromheader_64(_, _, _)),
    export_c_func!(NXGetArchInfoFromCpuType(_, _)),
    export_c_func!(NXGetArchInfoFromName(_)),
    export_c_func!(NXGetLocalArchInfo()),
    export_c_func!(NXGetAllArchInfos()),
];

#[cfg(test)]
mod getsectbynamefromheader_tests {
    use super::*;

    fn name(text: &str) -> [u8; 16] {
        let mut field = [0u8; 16];
        field[..text.len()].copy_from_slice(text.as_bytes());
        field
    }

    /// A 32-bit mach_header with one LC_SEGMENT holding two sections.
    fn header_with_sections() -> Vec<u8> {
        let mut header = vec![0u8; SIZEOF_MACH_HEADER as usize];
        header[0..4].copy_from_slice(&0xfeed_faceu32.to_le_bytes());
        header[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds
        let segment_len = SIZEOF_SEGMENT_COMMAND + 2 * SIZEOF_SECTION;
        header[20..24].copy_from_slice(&segment_len.to_le_bytes());

        let mut segment = vec![0u8; SIZEOF_SEGMENT_COMMAND as usize];
        segment[0..4].copy_from_slice(&LC_SEGMENT.to_le_bytes());
        segment[4..8].copy_from_slice(&segment_len.to_le_bytes());
        segment[8..24].copy_from_slice(&name("__DATA"));
        segment[48..52].copy_from_slice(&2u32.to_le_bytes()); // nsects
        header.extend_from_slice(&segment);

        for section_name in ["__data", "__objc_imageinfo"] {
            let mut section = vec![0u8; SIZEOF_SECTION as usize];
            section[..16].copy_from_slice(&name(section_name));
            section[16..32].copy_from_slice(&name("__DATA"));
            header.extend_from_slice(&section);
        }
        header
    }

    fn header_64_with_section() -> Vec<u8> {
        let segment_len = SIZEOF_SEGMENT_COMMAND_64 + SIZEOF_SECTION_64;
        let mut header = vec![0u8; SIZEOF_MACH_HEADER_64 as usize];
        header[0..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        header[16..20].copy_from_slice(&1u32.to_le_bytes());
        header[20..24].copy_from_slice(&segment_len.to_le_bytes());

        let mut segment = vec![0u8; SIZEOF_SEGMENT_COMMAND_64 as usize];
        segment[0..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
        segment[4..8].copy_from_slice(&segment_len.to_le_bytes());
        segment[8..24].copy_from_slice(&name("__DATA"));
        segment[64..68].copy_from_slice(&1u32.to_le_bytes());
        header.extend_from_slice(&segment);

        let mut section = vec![0u8; SIZEOF_SECTION_64 as usize];
        section[..16].copy_from_slice(&name("__objc_data"));
        section[16..32].copy_from_slice(&name("__DATA"));
        section[48..56].copy_from_slice(&0x1_2345u64.to_le_bytes());
        header.extend_from_slice(&section);
        header
    }

    #[test]
    fn finds_a_section_by_segment_and_name() {
        let header = header_with_sections();
        let expected =
            SIZEOF_MACH_HEADER + SIZEOF_SEGMENT_COMMAND + SIZEOF_SECTION;
        let objc = name("__objc_imageinfo");
        let found = find_section_offset(&header, &name("__DATA"), &objc);
        assert_eq!(found, Some(expected));

        let first =
            SIZEOF_MACH_HEADER + SIZEOF_SEGMENT_COMMAND;
        let data_section = name("__data");
        let data_segment = name("__DATA");
        let found = find_section_offset(&header, &data_segment, &data_section);
        assert_eq!(found, Some(first));
    }

    #[test]
    fn skips_commands_that_are_not_segments() {
        let mut header = header_with_sections();
        // Insert an LC_UUID ahead of the LC_SEGMENT.
        let mut uuid = vec![0u8; 24];
        uuid[0..4].copy_from_slice(&0x1bu32.to_le_bytes());
        uuid[4..8].copy_from_slice(&24u32.to_le_bytes());
        let at = SIZEOF_MACH_HEADER as usize;
        header.splice(at..at, uuid);
        header[16..20].copy_from_slice(&2u32.to_le_bytes());
        let sizeofcmds = u32::from_le_bytes([
            header[20], header[21], header[22], header[23],
        ]);
        header[20..24].copy_from_slice(&(sizeofcmds + 24).to_le_bytes());

        let expected = SIZEOF_MACH_HEADER
            + 24
            + SIZEOF_SEGMENT_COMMAND
            + SIZEOF_SECTION;
        let objc = name("__objc_imageinfo");
        let found = find_section_offset(&header, &name("__DATA"), &objc);
        assert_eq!(found, Some(expected));
    }

    #[test]
    fn rejects_a_short_named_field_and_a_missing_section() {
        let header = header_with_sections();
        // strncmp semantics: "__dat" does not match "__data".
        let data = name("__DATA");
        let text = name("__TEXT");
        let dat = name("__dat");
        let data_section = name("__data");
        assert_eq!(find_section_offset(&header, &data, &dat), None);
        assert_eq!(find_section_offset(&header, &text, &data_section), None);
        assert_eq!(find_section_offset(&[], &data, &data_section), None);
    }

    #[test]
    fn finds_64_bit_section_and_rejects_malformed_command_bounds() {
        let mut header = header_64_with_section();
        let expected = SIZEOF_MACH_HEADER_64 + SIZEOF_SEGMENT_COMMAND_64;
        assert_eq!(
            find_section_offset_64(&header, &name("__DATA"), &name("__objc_data")),
            Some(expected)
        );
        header[SIZEOF_MACH_HEADER_64 as usize + 4..SIZEOF_MACH_HEADER_64 as usize + 8]
            .copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(
            find_section_offset_64(&header, &name("__DATA"), &name("__objc_data")),
            None
        );
        let mut header = header_64_with_section();
        header[SIZEOF_MACH_HEADER_64 as usize + 64..SIZEOF_MACH_HEADER_64 as usize + 68]
            .copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            find_section_offset_64(&header, &name("__DATA"), &name("__objc_data")),
            None
        );
        header[20..24].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            find_section_offset_64(&header, &name("__DATA"), &name("__objc_data")),
            None
        );
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn host_image_has_a_readable_install_name_and_bounded_commands() {
        let _lock = crate::environment::ENVIRONMENT_TEST_LOCK.lock().unwrap();
        let options = crate::options::Options {
            headless: true,
            popup_errors: false,
            ..Default::default()
        };
        let icon = crate::image::Image::from_pixels(1, 1, vec![0; 4]);
        let mut env = Environment::new_without_app(options, icon).unwrap();
        let path = crate::libc::SYSTEM_C.path;
        env.dyld
            .load_host_image(&mut env.mem, &crate::libc::SYSTEM_C)
            .unwrap();
        let image = *images(&mut env).last().unwrap();
        assert_eq!(env.mem.cstr_at(image.name), path.as_bytes());
        assert_eq!(read_u32(&env, image.header), 0xfeedface);
        let end = image.header + MACH_HEADER_SIZE + read_u32(&env, image.header + 20);
        let segment = image.header + MACH_HEADER_SIZE;
        assert_eq!(read_u32(&env, segment), LC_SEGMENT);
        assert_eq!(read_u32(&env, segment + 4), SEGMENT_COMMAND_SIZE + SECTION_SIZE);
        let id = segment + read_u32(&env, segment + 4);
        assert_eq!(read_u32(&env, id), 0xd);
        assert_eq!(id + read_u32(&env, id + 4), end);
        assert_eq!(id + read_u32(&env, id + 8), image.name.to_bits());
        let count = _dyld_image_count(&mut env);
        assert!(_dyld_get_image_name(&mut env, count).is_null());
        assert_eq!(_dyld_get_image_header(&mut env, count), 0);
    }
}
