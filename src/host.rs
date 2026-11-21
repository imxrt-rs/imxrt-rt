//! Host-side configurations for the target.
//!
//! See [`RuntimeBuilder::build`] to understand the linker script generation
//! steps.

// Please explicitly match all `Family` variants. If someone wants to add
// a new `Family`, this will show help them find all the settings they need
// to consider.
#![warn(clippy::wildcard_enum_match_arm)]

use std::{
    env,
    fmt::Display,
    fs,
    io::{self, Write},
    ops::{Bound, Range, RangeBounds},
    path::PathBuf,
    rc::Rc,
};

/// Memory partitions.
///
/// Use with [`RuntimeBuilder`] to specify the placement of sections
/// in the final program. Note that the `RuntimeBuilder` only does limited
/// checks on memory placements. Generally, it's OK to place data in ITCM,
/// and instructions in DTCM; however, this isn't recommended for optimal
/// performance.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// Place the section in (external) flash.
    ///
    /// Reads and writes are translated into commands on an external
    /// bus, like FlexSPI.
    Flash,
    /// Place the section in data tightly coupled memory (DTCM).
    Dtcm,
    /// Place the section in instruction tightly coupled memory (ITCM).
    Itcm,
    /// Place the section in on-chip RAM (OCRAM).
    ///
    /// If your chip includes dedicated OCRAM memory, the implementation
    /// utilizes that OCRAM before utilizing any FlexRAM OCRAM banks.
    Ocram,
}

/// The FlexSPI peripheral that interfaces your flash chip.
///
/// The [`RuntimeBuilder`] selects `FlexSpi1` for nearly all chip
/// families. However, it selects `FlexSpi2` for the 1064 in order
/// to utilize its on-board flash. You can override the selection
/// using [`RuntimeBuilder::flexspi()`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexSpi {
    /// Interface flash using FlexSPI 1.
    FlexSpi1,
    /// Interface flash using FlexSPI 2.
    FlexSpi2,
}

/// The MCU core.
///
/// When supplied, the program's memory map varies. It
/// may also change the inclusion of boot headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum Core {
    /// The part's primary core.
    ///
    /// The primary core is the one that usually executes
    /// out of power-on reset. Note that this "primary"
    /// core assumes that you haven't changed the boot
    /// fuses to vary the boot core.
    ///
    /// This is the only option on 10xx parts. For 11xx
    /// parts, this is the Cortex-M7. For 1180 parts,
    /// this is the Cortex-M33.
    #[default]
    Primary,
    /// The secondary core, if available.
    ///
    /// For 11xx parts, this is the Cortex-M4. For 1180
    /// parts, this is the Cortex-M7.
    Secondary,
}

impl FlexSpi {
    fn family_default(family: Family) -> Self {
        match family {
            Family::Imxrt1064 => FlexSpi::FlexSpi2,
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1160
            | Family::Imxrt1170
            | Family::Imxrt1180 => FlexSpi::FlexSpi1,
        }
    }
    fn start_address(self, family: Family) -> Option<u32> {
        match (self, family) {
            // FlexSPI1, 10xx
            (
                FlexSpi::FlexSpi1,
                Family::Imxrt1010
                | Family::Imxrt1015
                | Family::Imxrt1020
                | Family::Imxrt1040
                | Family::Imxrt1050
                | Family::Imxrt1060
                | Family::Imxrt1064,
            ) => Some(0x6000_0000),
            // FlexSPI2 not available on 10xx families
            (
                FlexSpi::FlexSpi2,
                Family::Imxrt1010 | Family::Imxrt1015 | Family::Imxrt1020 | Family::Imxrt1050,
            ) => None,
            // FlexSPI 2 available on 10xx families
            (FlexSpi::FlexSpi2, Family::Imxrt1040 | Family::Imxrt1060 | Family::Imxrt1064) => {
                Some(0x7000_0000)
            }
            // 11xx support
            (FlexSpi::FlexSpi1, Family::Imxrt1160) => Some(0x3000_0000),
            (FlexSpi::FlexSpi2, Family::Imxrt1160) => Some(0x6000_0000),
            (FlexSpi::FlexSpi1, Family::Imxrt1170) => Some(0x3000_0000),
            (FlexSpi::FlexSpi2, Family::Imxrt1170) => Some(0x6000_0000),
            (FlexSpi::FlexSpi1, Family::Imxrt1180) => Some(0x2800_0000),
            (FlexSpi::FlexSpi2, Family::Imxrt1180) => Some(0x0400_0000),
        }
    }
    fn supported_for_family(self, family: Family) -> bool {
        self.start_address(family).is_some()
    }
}

impl Display for Memory {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Flash => f.write_str("FLASH"),
            Self::Itcm => f.write_str("ITCM"),
            Self::Dtcm => f.write_str("DTCM"),
            Self::Ocram => f.write_str("OCRAM"),
        }
    }
}

/// Define an alias for `name` that maps to a memory block named `placement`.
fn region_alias(output: &mut dyn Write, name: &str, placement: Memory) -> io::Result<()> {
    writeln!(output, "REGION_ALIAS(\"REGION_{name}\", {placement});")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FlashOpts {
    size: usize,
    offset: u32,
    flexspi: FlexSpi,
    boot_header: bool,
}

impl FlashOpts {
    /// Produce the flash address of the image within
    /// FlexSPI memory.
    fn flash_origin(&self, family: Family) -> Option<u32> {
        self.flexspi
            .start_address(family)
            .map(|start_address| start_address + self.offset)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EnvOverride {
    default: usize,
    env: Option<String>,
}

impl EnvOverride {
    const fn new(default: usize) -> Self {
        Self { default, env: None }
    }
    fn set_env_key(&mut self, key: String) {
        self.env = Some(key);
    }
    fn read(&self) -> Result<usize, Box<dyn std::error::Error>> {
        if let Some(env) = &self.env {
            // If the user sets multiple environment variables for the same runtime
            // property (like stack, heap), we will only re-run when the variable
            // we care about changes. An example might help:
            //
            //      let mut bldr = RuntimeBuilder::from_flexspi(/* ... */);
            //      bldr.stack_size_env_override("COMMON_STACK");
            //      if special_condition() {
            //          bldr.stack_size_env_override("SPECIAL_STACK");
            //      }
            //
            // If we take the branch, then we re-run the build if SPECIAL_STACK
            // changes. Otherwise, we re-run if COMMON_STACK changes.
            //
            // I previously put this into `set_env_key`. That would mean we re-run
            // the build if _either_ enviroment variable changes. But then I thought
            // about the user who writes their build script like
            //
            //      if special_condition() {
            //          bldr.stack_size_env_override("SPECIAL_STACK");
            //      } else {
            //          bldr.stack_size_env_override("COMMON_STACK");
            //      }
            //
            // and how that would introduce different re-run behavior than the first
            // example, even though the variable selection is the same. Coupling the
            // re-run behavior to the variable selection behavior seems less surprising.
            println!("cargo:rerun-if-env-changed={env}");
        }

        if let Some(val) = self.env.as_ref().and_then(|key| env::var(key).ok()) {
            let val = if val.ends_with('k') || val.ends_with('K') {
                val[..val.len() - 1].parse::<usize>()? * 1024
            } else {
                val.parse::<usize>()?
            };
            Ok(val)
        } else {
            Ok(self.default)
        }
    }
}

/// The MECC64 controller configuration.
///
/// MECC64 manages ECC for dedicated OCRAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mecc64 {
    /// The OCRAM ECC engine is disabled.
    #[default]
    Disable,
    /// The OCRAM ECC engine is enabled.
    Enable,
}

impl Mecc64 {
    const fn is_enable(self) -> bool {
        match self {
            Self::Enable => true,
            Self::Disable => false,
        }
    }
    const fn is_disable(self) -> bool {
        !self.is_enable()
    }
}

/// The FlexRAM ECC controller configuration.
///
/// FlexRAM manages ECC for TCM and FlexRAM-allocated
/// OCRAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexRamEcc {
    /// The FlexRAM ECC engine is disabled.
    #[default]
    Disable,
    /// The FlexRAM ECC engine is enabled.
    Enable,
}

impl FlexRamEcc {
    const fn is_enable(self) -> bool {
        match self {
            Self::Enable => true,
            Self::Disable => false,
        }
    }
    const fn is_disable(self) -> bool {
        !self.is_enable()
    }
}

/// A simpler, dyn-compatible RangeBound.
trait SimpleRangeBounds<T> {
    fn start_bound(&self) -> Bound<&T>;
    fn end_bound(&self) -> Bound<&T>;
}

impl<T, X> SimpleRangeBounds<T> for X
where
    X: RangeBounds<T>,
{
    fn start_bound(&self) -> Bound<&T> {
        <X as RangeBounds<T>>::start_bound(self)
    }
    fn end_bound(&self) -> Bound<&T> {
        <X as RangeBounds<T>>::end_bound(self)
    }
}

/// Describes a user-specified memory bound.
#[repr(transparent)]
#[derive(Clone)]
struct MemoryBounds(Rc<dyn SimpleRangeBounds<usize>>);

impl std::fmt::Debug for MemoryBounds {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("MemoryBounds")
            .field(&self.0.start_bound())
            .field(&self.0.end_bound())
            .finish()
    }
}

impl std::cmp::PartialEq for MemoryBounds {
    fn eq(&self, other: &Self) -> bool {
        self.0.start_bound() == other.0.start_bound() && self.0.end_bound() == other.0.end_bound()
    }
}
impl std::cmp::Eq for MemoryBounds {}

/// Bound the subrange within the given range.
fn into_subrange<T: SimpleRangeBounds<usize> + ?Sized>(
    range: &Range<usize>,
    subrange: &T,
) -> Range<usize> {
    let start = match subrange.start_bound() {
        Bound::Included(start) => range.start.max(*start).min(range.end),
        // I guess someone could implement their RangeBounds this way...
        Bound::Excluded(start) => range.start.max(start.saturating_add(1)).min(range.end),
        Bound::Unbounded => range.start.min(range.end),
    };
    let end = match subrange.end_bound() {
        Bound::Included(end) => range.end.min(end.saturating_add(1)).max(start),
        Bound::Excluded(end) => range.end.min(*end).max(start),
        Bound::Unbounded => range.end.max(start),
    };
    start..end
}

/// Builder for the i.MX RT runtime.
///
/// `RuntimeBuilder` let you assign sections to memory regions. It also lets
/// you partition FlexRAM DTCM/ITCM/OCRAM. Call [`build()`](RuntimeBuilder::build) to commit the
/// runtime configuration.
///
/// # Behaviors
///
/// The implementation tries to place the stack in the lowest-possible memory addresses.
/// This means the stack will grow down into reserved memory below DTCM and OCRAM for most
/// chip families. The outlier is the 1170, where the stack will grow into OCRAM backdoor for
/// the CM4 coprocessor. Be careful here...
///
/// Similarly, the implementation tries to place the heap in the highest-possible memory
/// addresses. This means the heap will grow up into reserved memory above DTCM and OCRAM
/// for most chip families.
///
/// The vector table requires a 1024-byte alignment. The vector table's placement is prioritized
/// above all other sections, except the stack. If placing the stack and vector table in the
/// same section (which is the default behavior), consider keeping the stack size as a multiple
/// of 1 KiB to minimize internal fragmentation.
///
/// # Default values
///
/// The example below demonstrates the default `RuntimeBuilder` memory placements,
/// stack sizes, heap sizes, and additional configurations.
///
/// ```
/// use imxrt_rt::{Core, Family, RuntimeBuilder, Memory, Mecc64, FlexRamEcc};
///
/// const FLASH_SIZE: usize = 16 * 1024;
/// let family = Family::Imxrt1060;
///
/// let mut b = RuntimeBuilder::from_flexspi(family, FLASH_SIZE);
/// // FlexRAM layout represent default fuse values.
/// b.flexram_layout(family.default_flexram_layout());
/// b.text(Memory::Itcm);    // Copied from flash.
/// b.rodata(Memory::Ocram); // Copied from flash.
/// b.data(Memory::Ocram);   // Copied from flash.
/// b.vectors(Memory::Dtcm); // Copied from flash.
/// b.bss(Memory::Ocram);
/// b.uninit(Memory::Ocram);
/// b.stack(Memory::Dtcm);
/// b.stack_size(8 * 1024);  // 8 KiB stack.
/// b.heap(Memory::Dtcm);    // Heap in DTCM...
/// b.heap_size(0);          // ...but no space given to the heap.
/// b.linker_script_name("imxrt-link.x");
/// b.device_script_name("device.x");
/// b.flexram_ecc(FlexRamEcc::Disable);
/// b.core(Core::Primary);
/// b.mecc64(Mecc64::Disable);
/// b.ocram_bound(..);
///
/// assert_eq!(b, RuntimeBuilder::from_flexspi(family, FLASH_SIZE));
/// ```
///
/// Note that, if you specify [`FlexRamBanks`], the corresponding
/// layout may be different than the default layout.
///
/// ```
/// # use imxrt_rt::{Family, RuntimeBuilder, Memory};
/// # const FLASH_SIZE: usize = 16 * 1024;
/// # let family = Family::Imxrt1060;
/// let mut b = RuntimeBuilder::from_flexspi(family, FLASH_SIZE);
/// b.flexram_banks(family.default_flexram_banks());
/// assert_ne!(b, RuntimeBuilder::from_flexspi(family, FLASH_SIZE));
/// ```
///
/// # Environment overrides
///
/// Certain memory regions, like the stack and heap, can be sized using environment
/// variables. As the provider of the runtime, you can use `*_env_override` methods
/// to select the environment variable(s) that others may use to set the size, in bytes,
/// for these memory regions.
///
/// The rest of this section describes how environment variables interact with other
/// methods on this builder. Although the examples use stack size, the concepts apply
/// to all regions that can be sized with environment variables.
///
/// ```no_run
/// # use imxrt_rt::{Family, RuntimeBuilder, Memory};
/// # const FLASH_SIZE: usize = 16 * 1024;
/// # let family = Family::Imxrt1060;
/// RuntimeBuilder::from_flexspi(family, FLASH_SIZE)
///     .stack_size_env_override("YOUR_STACK_SIZE")
///     // ...
///     # .build().unwrap();
/// ```
///
/// In the above example, if a user set an environment variable `YOUR_STACK_SIZE=1024`, then
/// the runtime's stack size is 1024. Otherwise, the stack size is the default stack size.
///
/// > As a convenience, a user can use a `k` or `K` suffix to specify multiples of 1024 bytes.
/// > For example, the environment variables `YOUR_STACK_SIZE=4k` and `YOUR_STACK_SIZE=4K` are
/// > each equivalent to `YOUR_STACK_SIZE=4096`.
///
/// ```no_run
/// # use imxrt_rt::{Family, RuntimeBuilder, Memory};
/// # const FLASH_SIZE: usize = 16 * 1024;
/// # let family = Family::Imxrt1060;
/// RuntimeBuilder::from_flexspi(family, FLASH_SIZE)
///     .stack_size_env_override("YOUR_STACK_SIZE")
///     .stack_size(2048)
///     // ...
///     # .build().unwrap();
///
/// RuntimeBuilder::from_flexspi(family, FLASH_SIZE)
///     .stack_size(2048)
///     .stack_size_env_override("YOUR_STACK_SIZE")
///     // ...
///     # .build().unwrap();
/// ```
///
/// In the above example, the two builders produce the same runtime. The builder
/// selects the stack size from the environment variable, if available. Otherwise,
/// the stack size is 2048 bytes. The call order is irrelevant, since the builder
/// doesn't consult the environment until you invoke [`build()`](Self::build).
///
/// ```no_run
/// # use imxrt_rt::{Family, RuntimeBuilder, Memory};
/// # const FLASH_SIZE: usize = 16 * 1024;
/// # let family = Family::Imxrt1060;
/// RuntimeBuilder::from_flexspi(family, FLASH_SIZE)
///     .stack_size_env_override("INVALIDATED")
///     .stack_size_env_override("YOUR_STACK_SIZE")
///     // ...
///     # .build().unwrap();
/// ````
///
/// In the above example, `YOUR_STACK_SIZE` invalidates the call with `INVALIDATED`.
/// Therefore, `YOUR_STACK_SIZE` controls the stack size, if set. Otherwise, the stack
/// size is the default stack size.
///
/// # ECC RAM
///
/// Only some MCU families support ECC protection on RAM. There's two controllers supported
/// by the runtime:
///
/// - MECC64, protecting dedicated OCRAM.
/// - FlexRAM ECC, protecting TCM and FlexRAM-allocated OCRAM.
///
/// Use [`flexram_ecc`](Self::flexram_ecc) and [`mecc64`](Self::mecc64) to configure each
/// controller. If your MCU family doesn't support the given controller, then the runtime
/// builder will panic on your host.
///
/// When you enable MECC64, it's enabled on both the OCRAM1 and OCRAM2 regions.
/// Software does not provide an API to separate the configuration per OCRAM region.
///
/// When you enable FlexRAM ECC, the protection spans depend on your fuse configuration.
///
/// Typically, the runtime builder will treat dedicated OCRAM and FlexRAM-allocated OCRAM
/// as a single, contiguous RAM region. However, if any ECC controller requires memory banks
/// in between those two allocations, then the runtime allocates the OCRAM region into the
/// *dedicated* OCRAM banks. To minimize the impact of this partition, minimize your FlexRAM
/// OCRAM banks.
///
/// # Secondary core
///
/// Change [`RuntimeBuilder::core`] to link the program for a secondary core,
/// if supported by your family. You're expected to use the primary core to
/// boot the secondary core. You should skip the boot headers when linking the
/// program, using [`RuntimeBuilder::in_flash`]. Generally, the design assumes
/// that the usual primary core boots first out of power-on reset.
///
/// The runtime guarantees that the vector table is the first object linked
/// into secondary core's image. Similar to the primary core, the secondary
/// core's reset handler is XiP, and it can relocate itself from flash into its
/// accessible RAM regions.
///
/// ITCM and DTCM are distinct from the primary core. However, flash and
/// OCRAM are shared. You're responsible for partitioning these regions. Use
/// [`ocram_bound`](Self::ocram_bound) to restrict each core's OCRAM.
///
/// You must maintain the following settings across your runtime builders:
///
/// - The [`Family`].
/// - The FlexRAM layout.
/// - The ECC RAM settings.
///
/// The secondary core does not configure FlexRAM or any flexible RAM regions.
/// However, you must maintain the same settings used for your primary core.
/// If the settings mismatch, the secondary core may believe it has access to
/// FlexRAM-allocated regions that are not unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeBuilder {
    family: Family,
    flexram_layout: FlexRamLayout,
    text: Memory,
    rodata: Memory,
    data: Memory,
    vectors: Memory,
    bss: Memory,
    uninit: Memory,
    stack: Memory,
    stack_size: EnvOverride,
    heap: Memory,
    heap_size: EnvOverride,
    flash_opts: Option<FlashOpts>,
    linker_script_name: String,
    device_script_name: String,
    flexram_ecc: FlexRamEcc,
    mecc64: Mecc64,
    ocram_bounds: MemoryBounds,
    core: Core,
}

const DEFAULT_LINKER_SCRIPT_NAME: &str = "imxrt-link.x";
const DEFAULT_DEVICE_SCRIPT_NAME: &str = "device.x";

impl RuntimeBuilder {
    fn new(family: Family, flash_opts: Option<FlashOpts>) -> Self {
        Self {
            family,
            flexram_layout: family.default_flexram_layout(),
            text: Memory::Itcm,
            rodata: Memory::Ocram,
            data: Memory::Ocram,
            vectors: Memory::Dtcm,
            bss: Memory::Ocram,
            uninit: Memory::Ocram,
            stack: Memory::Dtcm,
            stack_size: EnvOverride::new(8 * 1024),
            heap: Memory::Dtcm,
            heap_size: EnvOverride::new(0),
            flash_opts,
            linker_script_name: DEFAULT_LINKER_SCRIPT_NAME.into(),
            device_script_name: DEFAULT_DEVICE_SCRIPT_NAME.into(),
            flexram_ecc: FlexRamEcc::Disable,
            mecc64: Mecc64::Disable,
            ocram_bounds: MemoryBounds(Rc::new(..)),
            core: Core::default(),
        }
    }

    /// Creates a runtime that can execute and load contents from
    /// FlexSPI flash.
    ///
    /// `flash_size` is the size of your flash component, in bytes.
    pub fn from_flexspi(family: Family, flash_size: usize) -> Self {
        Self::new(
            family,
            Some(FlashOpts {
                size: flash_size,
                offset: 0,
                boot_header: true,
                flexspi: FlexSpi::family_default(family),
            }),
        )
    }

    /// Allocate a flash partition for this program to be booted by your software.
    ///
    /// `partition_size` is the size of the flash allocation, in bytes, for this
    /// program. `partition_offset` describes the byte offset where the partition
    /// starts. The offset is from the start of the FlexSPI memory region.
    ///
    /// The program constructed at this flash location cannot be booted by NXP's boot
    /// ROM. You should bring your own software to execute this program. Note that
    /// [the runtime behaviors](RuntimeBuilder) ensure that the vector table is placed
    /// in flash at the given `partition_offset`.
    ///
    /// To compute a partition offset from two absolute flash addresses, use
    /// [`Family::flexspi_start_addr`] to learn the FlexSPI starting address.
    pub fn in_flash(family: Family, partition_size: usize, partition_offset: u32) -> Self {
        Self::new(
            family,
            Some(FlashOpts {
                size: partition_size,
                offset: partition_offset,
                boot_header: false,
                flexspi: FlexSpi::family_default(family),
            }),
        )
    }

    /// Create a runtime that executes from RAM.
    pub fn from_ram(family: Family) -> Self {
        Self::new(family, None)
    }

    /// Set the FlexRAM bank allocation.
    ///
    /// Use this to customize the sizes of DTCM, ITCM, and OCRAM.
    /// See the `FlexRamBanks` documentation for requirements on the
    /// bank allocations.
    pub fn flexram_banks(&mut self, flexram_banks: FlexRamBanks) -> &mut Self {
        self.flexram_layout(flexram_banks.to_flexram_layout())
    }

    /// Set the FlexRAM bank layout.
    ///
    /// Use this to customize the sizes of DTCM, ITCM, and OCRAM.
    /// This also gives control of the bank assignment in the FlexRAM
    /// controller.
    pub fn flexram_layout(&mut self, flexram_layout: FlexRamLayout) -> &mut Self {
        self.flexram_layout = flexram_layout;
        self
    }

    /// Set the memory placement for code.
    pub fn text(&mut self, memory: Memory) -> &mut Self {
        self.text = memory;
        self
    }
    /// Set the memory placement for read-only data.
    pub fn rodata(&mut self, memory: Memory) -> &mut Self {
        self.rodata = memory;
        self
    }
    /// Set the memory placement for mutable data.
    pub fn data(&mut self, memory: Memory) -> &mut Self {
        self.data = memory;
        self
    }
    /// Set the memory placement for the vector table.
    pub fn vectors(&mut self, memory: Memory) -> &mut Self {
        self.vectors = memory;
        self
    }
    /// Set the memory placement for zero-initialized data.
    pub fn bss(&mut self, memory: Memory) -> &mut Self {
        self.bss = memory;
        self
    }
    /// Set the memory placement for uninitialized data.
    pub fn uninit(&mut self, memory: Memory) -> &mut Self {
        self.uninit = memory;
        self
    }
    /// Set the memory placement for stack memory.
    pub fn stack(&mut self, memory: Memory) -> &mut Self {
        self.stack = memory;
        self
    }
    /// Set the size, in bytes, of the stack.
    pub fn stack_size(&mut self, bytes: usize) -> &mut Self {
        self.stack_size.default = bytes;
        self
    }
    /// Let end users override the stack size using an environment variable.
    ///
    /// See the [environment overrides](Self#environment-overrides) documentation
    /// for more information.
    pub fn stack_size_env_override(&mut self, key: impl AsRef<str>) -> &mut Self {
        self.stack_size.set_env_key(key.as_ref().into());
        self
    }
    /// Set the memory placement for the heap.
    ///
    /// Note that the default heap has no size. Use [`heap_size`](Self::heap_size)
    /// to allocate space for a heap.
    pub fn heap(&mut self, memory: Memory) -> &mut Self {
        self.heap = memory;
        self
    }
    /// Set the size, in bytes, of the heap.
    pub fn heap_size(&mut self, bytes: usize) -> &mut Self {
        self.heap_size.default = bytes;
        self
    }
    /// Let end users override the heap size using an environment variable.
    ///
    /// See the [environment overrides](Self#environment-overrides) documentation
    /// for more information.
    pub fn heap_size_env_override(&mut self, key: impl AsRef<str>) -> &mut Self {
        self.heap_size.set_env_key(key.as_ref().into());
        self
    }
    /// Set the FlexSPI peripheral that interfaces flash.
    ///
    /// See the [`FlexSpi`] to understand the default values.
    /// If this builder is not configuring a flash-loaded runtime, this
    /// call is silently ignored.
    pub fn flexspi(&mut self, peripheral: FlexSpi) -> &mut Self {
        if let Some(flash_opts) = &mut self.flash_opts {
            flash_opts.flexspi = peripheral;
        }
        self
    }

    /// Override the boot header configuration.
    ///
    /// By default, a runtime constructed using [`from_flexspi`](Self::from_flexspi) includes a boot header
    /// for compatibility with NXP's boot ROM. However, a runtime constructed using [`in_flash`](Self::in_flash)
    /// lacks this boot header; you're expected to bring your own bootloader.
    ///
    /// This call lets you change that default behavior. If this builder is not configuring a flash-loaded
    /// runtime, this is silently ignored.
    pub fn boot_header(&mut self, boot_header: bool) -> &mut Self {
        if let Some(flash_opts) = &mut self.flash_opts {
            flash_opts.boot_header = boot_header;
        }
        self
    }

    /// Set the name of the linker script file.
    ///
    /// You can use this to customize the linker script name for your users.
    /// See the [crate-level documentation](crate#linker-script) for more
    /// information.
    pub fn linker_script_name(&mut self, name: &str) -> &mut Self {
        self.linker_script_name = name.into();
        self
    }

    /// Set the name of the device's linker file that's included by the
    /// runtime's linker script.
    ///
    /// By default, the device PAC is expected to place a file named
    /// `device.x` on the linker search path. The runtime's linker script
    /// includes that `device.x` file when the "device" crate feature is
    /// enabled.
    ///
    /// This method lets you change the name of that included file.
    pub fn device_script_name(&mut self, name: &str) -> &mut Self {
        self.device_script_name = name.into();
        self
    }

    /// Enable or disable ECC for FlexRAM.
    ///
    /// The ECC can protect TCM regions, along with OCRAM banks allocated
    /// through FlexRAM. See [ECC RAM](Self#ecc-ram) for more information.
    ///
    /// By default, this is disabled.
    pub fn flexram_ecc(&mut self, enable: FlexRamEcc) -> &mut Self {
        self.flexram_ecc = enable;
        self
    }

    /// Enable or disable MECC64 for external OCRAM.
    ///
    /// This adds protection for the dedicate OCRAM banks.
    /// See [ECC RAM](Self#ecc-ram) for more information.
    ///
    /// By default, this is disabled.
    pub fn mecc64(&mut self, enable: Mecc64) -> &mut Self {
        self.mecc64 = enable;
        self
    }

    /// Bound the OCRAM memory range for this runtime.
    ///
    /// The range includes two absolute addresses. They're expected to reside
    /// within OCRAM. To understand the OCRAM region for your intended runtime,
    /// use [`Family::ocram_memory_capacity`].
    ///
    /// If either end is unbounded, the implementation clamps the bound to
    /// the region's capacity. Use this as a "don't care" hint. The default
    /// value is `..`.
    ///
    /// The implementation clamps your OCRAM within the available capacity. If
    /// your range is empty or doesn't overlap with the possible OCRAM memory,
    /// the builder applies the FlexRAM allocations, but your runtime won't be
    /// able to allocate sections into OCRAM.
    ///
    /// # Example
    ///
    /// Reserve the start of OCRAM for the boot ROM. The size of the reservation
    /// depends on your part and boot ROM; consult your reference manual.
    ///
    /// ```no_run
    /// use imxrt_rt::{RuntimeBuilder, Family, FlexRamEcc, Mecc64};
    ///
    /// const RESERVATION: usize = 48 * 1024;
    /// const FAMILY: Family = Family::Imxrt1060;
    ///
    /// let layout = FAMILY.default_flexram_layout();
    /// let mut bounds = FAMILY.ocram_memory_capacity(&layout, FlexRamEcc::Disable, Mecc64::Disable);
    /// bounds.start += RESERVATION;
    ///
    /// RuntimeBuilder::from_flexspi(FAMILY, 16 * 1024)
    ///     .ocram_bound(bounds)
    ///     // ...
    ///     # .build().unwrap();
    /// ```
    pub fn ocram_bound<T: RangeBounds<usize> + 'static>(&mut self, range: T) -> &mut Self {
        self.ocram_bounds = MemoryBounds(Rc::new(range));
        self
    }

    /// Change the target core for the program.
    pub fn core(&mut self, core: Core) -> &mut Self {
        self.core = core;
        self
    }

    /// Commit the runtime configuration.
    ///
    /// `build()` ensures that the generated linker script is available to the
    /// linker.
    ///
    /// # Errors
    ///
    /// The implementation ensures that your chip can support the FlexRAM bank
    /// allocation. An invalid allocation is signaled by an error.
    ///
    /// Returns an error if any of the following sections are placed in flash:
    ///
    /// - data
    /// - vectors
    /// - bss
    /// - uninit
    /// - stack
    /// - heap
    ///
    /// The implementation may rely on the _linker_ to signal other errors.
    /// For example, suppose a runtime configuration with no ITCM banks. If a
    /// section is placed in ITCM, that error could be signaled here, or through
    /// the linker. No matter the error path, the implementation ensures that there
    /// will be an error.
    pub fn build(&self) -> Result<(), Box<dyn std::error::Error>> {
        // Since `build` is called from a build script, the output directory
        // represents the path to the _user's_ crate.
        let out_dir = PathBuf::from(env::var("OUT_DIR")?);
        println!("cargo:rustc-link-search={}", out_dir.display());

        // The main linker script expects to INCLUDE this file. This file
        // uses region aliases to associate region names to actual memory
        // regions (see the Memory enum).
        let mut in_memory = Vec::new();
        self.write_linker_script(&mut in_memory)?;
        fs::write(out_dir.join(&self.linker_script_name), &in_memory)?;
        Ok(())
    }

    /// Write the generated linker script into the provided writer.
    ///
    /// Use this if you want more control over where the generated linker script
    /// ends up. Otherwise, you should prefer [`build()`](Self::build) for an
    /// easier experience.
    ///
    /// Unlike `build()`, this method does not ensure that the linker script is
    /// available to the linker. Additionally, this method does not consider
    /// the value set by [`linker_script_name`](Self::linker_script_name).
    ///
    /// # Errors
    ///
    /// See [`build()`](Self::build) to understand the possible errors.
    fn write_linker_script(
        &self,
        writer: &mut dyn Write,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.check_configurations()?;

        if let Some(flash_opts) = &self.flash_opts {
            self.write_flash_memory_map(writer, flash_opts)?;

            if flash_opts.boot_header {
                let boot_header_x = match self.family {
                    Family::Imxrt1010
                    | Family::Imxrt1015
                    | Family::Imxrt1020
                    | Family::Imxrt1040
                    | Family::Imxrt1050
                    | Family::Imxrt1060
                    | Family::Imxrt1064
                    | Family::Imxrt1160
                    | Family::Imxrt1170 => include_bytes!("host/imxrt-boot-header.x").as_slice(),
                    Family::Imxrt1180 => include_bytes!("host/imxrt-boot-header-1180.x").as_slice(),
                };
                writer.write_all(boot_header_x)?;
            }
        } else {
            self.write_ram_memory_map(writer)?;
        }

        if cfg!(feature = "device") {
            writeln!(writer, "INCLUDE {}", self.device_script_name)?;
        }

        // Keep these alias names in sync with the primary linker script.
        // The main linker script uses these region aliases for placing
        // sections. Then, the user specifies the actual placement through
        // the builder. This saves us the step of actually generating SECTION
        // commands.
        region_alias(writer, "TEXT", self.text)?;
        region_alias(writer, "VTABLE", self.vectors)?;
        region_alias(writer, "RODATA", self.rodata)?;
        region_alias(writer, "DATA", self.data)?;
        region_alias(writer, "BSS", self.bss)?;
        region_alias(writer, "UNINIT", self.uninit)?;

        region_alias(writer, "STACK", self.stack)?;
        region_alias(writer, "HEAP", self.heap)?;
        // Used in the linker script and / or target code.
        writeln!(writer, "__stack_size = {:#010X};", self.stack_size.read()?)?;
        writeln!(writer, "__heap_size = {:#010X};", self.heap_size.read()?)?;

        let itcm = self
            .family
            .itcm_region(self.flexram_layout.itcm_banks(), self.core);
        writeln!(writer, "__sitcm_reserve = 0;")?;
        let eitcm_reserve = if itcm.start() == 32 { 32 } else { 0 };
        writeln!(writer, "__eitcm_reserve = {eitcm_reserve};")?;

        if self.flash_opts.is_some() {
            // Runtime will see different VMA and LMA, and copy the sections.
            region_alias(writer, "LOAD_VTABLE", Memory::Flash)?;
            region_alias(writer, "LOAD_TEXT", Memory::Flash)?;
            region_alias(writer, "LOAD_RODATA", Memory::Flash)?;
            region_alias(writer, "LOAD_DATA", Memory::Flash)?;
        } else {
            // When the VMA and LMA are equal, the runtime performs no copies.
            region_alias(writer, "LOAD_VTABLE", self.vectors)?;
            region_alias(writer, "LOAD_TEXT", self.text)?;
            region_alias(writer, "LOAD_RODATA", self.rodata)?;
            region_alias(writer, "LOAD_DATA", self.data)?;
        }

        // Referenced in target code.
        let flexram_config = flexram_config(self.family, &self.flexram_layout);
        writeln!(writer, "__flexram_config = {flexram_config:#010X};",)?;

        // The target runtime looks at this value to predicate some pre-init instructions.
        // Could be helpful for binary identification, but it's an undocumented feature.
        writeln!(writer, "__imxrt_rt_v0.2 = {:#010X};", self.family.id(),)?;
        writeln!(writer, "__imxrt_rt_core = {:#010X};", self.core as u32)?;

        let link_x = include_bytes!("host/imxrt-link.x");
        writer.write_all(link_x)?;

        // ECC configurations, varying by user build settings, need to go at
        // the back. We're using a linker script to figure out the spans of
        // unused RAM regions for zeroing. We need the other sections placed
        // before we do that.
        self.write_ecc_config(writer)?;

        // "Standard" probe-rs metadata.
        let probe_rs_chip = LinkerBytes(self.family.probe_rs_chip());
        let probe_rs_version = LinkerBytes(b"0.1.0");
        writeln!(
            writer,
            "SECTIONS {{ .probe-rs.chip (INFO) : {{ {probe_rs_chip} }} .probe-rs.version (INFO) : {{ {probe_rs_version} }} }}"
        )?;

        // Custom probe-rs metadata.
        writeln!(
            writer,
            "SECTIONS {{ .probe-rs.imxrt.flexram (INFO) : {{ LONG({flexram_config:#010X}) }} }}"
        )?;

        Ok(())
    }

    /// Implement i.MX RT specific sanity checks.
    ///
    /// This might not check everything! If the linker may detect a condition, we'll
    /// let the linker do that.
    fn check_configurations(&self) -> Result<(), String> {
        if self.family.flexram_bank_count() < self.flexram_layout.len() {
            return Err(format!(
                "Chip {:?} only has {} total FlexRAM banks. Cannot allocate {:?}, a total of {} banks",
                self.family,
                self.family.flexram_bank_count(),
                self.flexram_layout,
                self.flexram_layout.len(),
            ));
        }
        let ocram_count = self.flexram_layout.ocram_banks();
        if ocram_count < self.family.bootrom_ocram_banks() {
            return Err(format!(
                "Chip {:?} requires at least {} OCRAM banks for the bootloader ROM",
                self.family,
                self.family.bootrom_ocram_banks()
            ));
        }
        if let Some(flash_opts) = &self.flash_opts
            && !flash_opts.flexspi.supported_for_family(self.family)
        {
            return Err(format!(
                "Chip {:?} does not support {:?}",
                self.family, flash_opts.flexspi
            ));
        }

        fn prevent_flash(name: &str, memory: Memory) -> Result<(), String> {
            if memory == Memory::Flash {
                Err(format!("Section '{name}' cannot be placed in flash"))
            } else {
                Ok(())
            }
        }
        macro_rules! prevent_flash {
            ($sec:ident) => {
                prevent_flash(stringify!($sec), self.$sec)
            };
        }

        prevent_flash!(data)?;
        prevent_flash!(vectors)?;
        prevent_flash!(bss)?;
        prevent_flash!(uninit)?;
        prevent_flash!(stack)?;
        prevent_flash!(heap)?;

        if self.flexram_ecc.is_enable() && !self.family.supports_flexram_ecc() {
            return Err(format!(
                "{:?} doesn't support FlexRAM-managed ECC",
                self.family
            ));
        }
        if self.mecc64.is_enable() && !self.family.supports_mecc64() {
            return Err(format!("{:?} doesn't support MECC64", self.family));
        }

        match self.core {
            Core::Primary => { /* Nothing to do */ }
            Core::Secondary => {
                if !self.family.has_secondary_core() {
                    return Err(format!("{:?} doesn't have a secondary core", self.family));
                }
            }
        }

        Ok(())
    }
}

impl RuntimeBuilder {
    /// Write RAM-like memory blocks.
    ///
    /// Skips a section if there's no FlexRAM block allocated. If a user references one
    /// of this skipped sections, linking fails.
    fn write_flexram_memories(&self, output: &mut dyn Write) -> io::Result<()> {
        let itcm_count = self.flexram_layout.itcm_banks();
        let dtcm_count = self.flexram_layout.dtcm_banks();
        let ocram_count = self.flexram_layout.ocram_banks();

        if itcm_count > 0 {
            let itcm = self.family.itcm_region(itcm_count, self.core);
            writeln!(output, "ITCM {itcm}")?;
        }
        if dtcm_count > 0 {
            let dtcm = self.family.dtcm_region(dtcm_count, self.core);
            writeln!(output, "DTCM {dtcm}")?;
        }

        let ocram = self
            .family
            .ocram_region(ocram_count, self.flexram_ecc, self.mecc64)
            .bounded(&self.ocram_bounds);
        if !ocram.is_empty() {
            writeln!(output, "OCRAM {ocram}",)?;
        }
        Ok(())
    }

    /// Generate the symbol content for ECC RAM configurations.
    fn write_ecc_config(&self, output: &mut dyn Write) -> io::Result<()> {
        let flexram_ecc = self.flexram_ecc;
        let mecc64 = self.mecc64;
        let itcm_count = self.flexram_layout.itcm_banks();
        let dtcm_count = self.flexram_layout.dtcm_banks();
        let ocram_count = self.flexram_layout.ocram_banks();
        let ocram = self
            .family
            .ocram_region(ocram_count, flexram_ecc, mecc64)
            .bounded(&self.ocram_bounds);

        let itcm_ecc = itcm_count > 0 && flexram_ecc.is_enable();
        let dtcm_ecc = dtcm_count > 0 && flexram_ecc.is_enable();
        let ocram_ecc = !ocram.is_empty() && (mecc64.is_enable() || flexram_ecc.is_enable());
        let any_ecc_ram = itcm_ecc || dtcm_ecc || ocram_ecc;

        if any_ecc_ram {
            writeln!(output, "SECTIONS {{")?;
        }
        if itcm_ecc {
            writeln!(
                output,
                "  .unused.itcm (NOLOAD) : ALIGN(8) {{ . = ALIGN(8); __sitcm_unused = .; . = ORIGIN(ITCM) + LENGTH(ITCM); __eitcm_unused = .; }} > ITCM"
            )?;
        } else {
            writeln!(output, "__sitcm_unused = 0; __eitcm_unused = 0;")?;
        }
        if dtcm_ecc {
            writeln!(
                output,
                "  .unused.dtcm (NOLOAD) : ALIGN(8) {{ . = ALIGN(8); __sdtcm_unused = .; . = ORIGIN(DTCM) + LENGTH(DTCM); __edtcm_unused = .; }} > DTCM"
            )?;
        } else {
            writeln!(output, "__sdtcm_unused = 0; __edtcm_unused = 0;")?;
        }
        if ocram_ecc {
            writeln!(
                output,
                "  .unused.ocram (NOLOAD) : ALIGN(8) {{ . = ALIGN(8); __socram_unused = .; . = ORIGIN(OCRAM) + LENGTH(OCRAM); __eocram_unused = .; }} > OCRAM"
            )?;
        } else {
            writeln!(output, "__socram_unused = 0; __eocram_unused = 0;")?;
        }
        if any_ecc_ram {
            writeln!(output, "}}")?;
        }

        let mut ecc_ram_config = 0_u32;
        if itcm_ecc {
            ecc_ram_config |= crate::ECC_ITCM_ACTIVE;
        }

        if dtcm_ecc {
            ecc_ram_config |= crate::ECC_DTCM_ACTIVE;
        }

        if ocram_ecc {
            ecc_ram_config |= crate::ECC_OCRAM_ACTIVE;
        }

        writeln!(output, "__ecc_ram_config = {ecc_ram_config:#010X};")?;
        Ok(())
    }

    /// Generate a linker script MEMORY command that includes a FLASH block.
    fn write_flash_memory_map(
        &self,
        output: &mut dyn Write,
        flash_opts: &FlashOpts,
    ) -> io::Result<()> {
        writeln!(
            output,
            "/* Memory map for '{:?}' with custom flash length {}. */",
            self.family, flash_opts.size
        )?;
        writeln!(output, "MEMORY {{")?;
        writeln!(
            output,
            "FLASH (RX) : ORIGIN = {:#X}, LENGTH = {:#X}",
            flash_opts
                .flash_origin(self.family)
                .expect("Already checked"),
            flash_opts.size
        )?;
        self.write_flexram_memories(output)?;
        writeln!(output, "}}")?;
        writeln!(output, "__fcb_offset = {:#X};", self.family.fcb_offset())?;
        Ok(())
    }

    /// Generate a linker script MEMORY command that supports RAM execution.
    ///
    /// It's like [`write_flash_memory_map`](Self::write_flash_memory_map), but
    /// it doesn't include the flash important tidbits.
    fn write_ram_memory_map(&self, output: &mut dyn Write) -> io::Result<()> {
        writeln!(
            output,
            "/* Memory map for '{:?}' that executes from RAM. */",
            self.family,
        )?;

        writeln!(output, "MEMORY {{")?;
        self.write_flexram_memories(output)?;
        writeln!(output, "}}")?;
        Ok(())
    }
}

/// A collection of `BYTE(...)`s written into a linker script.
struct LinkerBytes<'a>(&'a [u8]);
impl std::fmt::Display for LinkerBytes<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for byte in self.0 {
            write!(f, "BYTE({byte:#X});")?;
        }
        Ok(())
    }
}

/// i.MX RT chip family.
///
/// Chip families are designed by reference manuals and produce categories.
/// Supply this to a [`RuntimeBuilder`] in order to check runtime configurations.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Imxrt1010,
    Imxrt1015,
    Imxrt1020,
    Imxrt1040,
    Imxrt1050,
    Imxrt1060,
    Imxrt1064,
    Imxrt1160,
    Imxrt1170,
    Imxrt1180,
}

/// Adding a new MCU? You'll probably need to update
/// these methods.
impl Family {
    /// Family identifier.
    ///
    /// These values may be stored in the image and observe by the runtime
    /// initialzation routine. Make sure these numbers are kept in sync with
    /// any hard-coded values.
    const fn id(self) -> u32 {
        match self {
            Family::Imxrt1010 => 0x1010,
            Family::Imxrt1015 => 0x1015,
            Family::Imxrt1020 => 0x1020,
            Family::Imxrt1040 => 0x1040,
            Family::Imxrt1050 => 0x1050,
            Family::Imxrt1060 => 0x1060,
            Family::Imxrt1064 => 0x1064,
            Family::Imxrt1160 => 0x1160,
            Family::Imxrt1170 => 0x1170,
            Family::Imxrt1180 => 0x1180,
        }
    }
    /// Returns the probe-rs chip identifier.
    const fn probe_rs_chip(self) -> &'static [u8] {
        match self {
            Family::Imxrt1010 => b"mimxrt1010",
            Family::Imxrt1015 => b"mimxrt1015",
            Family::Imxrt1020 => b"mimxrt1020",
            Family::Imxrt1040 => b"mimxrt1040",
            Family::Imxrt1050 => b"mimxrt1050",
            Family::Imxrt1060 => b"mimxrt1060",
            Family::Imxrt1064 => b"mimxrt1064",
            Family::Imxrt1160 => b"mimxrt1160",
            Family::Imxrt1170 => b"mimxrt1170",
            Family::Imxrt1180 => b"mimxrt1180",
        }
    }
    const fn has_secondary_core(self) -> bool {
        match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064 => false,
            Family::Imxrt1160 | Family::Imxrt1170 | Family::Imxrt1180 => true,
        }
    }
    /// How many FlexRAM banks are available?
    pub const fn flexram_bank_count(self) -> usize {
        match self {
            Family::Imxrt1010 | Family::Imxrt1015 => 4,
            Family::Imxrt1020 => 8,
            Family::Imxrt1040 | Family::Imxrt1050 | Family::Imxrt1060 | Family::Imxrt1064 => 16,
            // No ECC support; treating all banks as equal.
            Family::Imxrt1160 | Family::Imxrt1170 => 16,
            Family::Imxrt1180 => 2,
        }
    }
    /// How large (bytes) is each FlexRAM bank?
    const fn flexram_bank_size(self) -> usize {
        match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064
            | Family::Imxrt1160
            | Family::Imxrt1170 => 32 * 1024,
            Family::Imxrt1180 => 128 * 1024,
        }
    }
    /// How many OCRAM banks does the boot ROM need?
    const fn bootrom_ocram_banks(self) -> usize {
        match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050 => 1,
            // 9.5.1. memory maps point at OCRAM2.
            Family::Imxrt1060 | Family::Imxrt1064 => 0,
            // Boot ROM uses dedicated OCRAM1.
            Family::Imxrt1160 | Family::Imxrt1170 | Family::Imxrt1180 => 0,
        }
    }
    /// Where's the FlexSPI configuration bank located?
    fn fcb_offset(self) -> usize {
        match self {
            Family::Imxrt1010 | Family::Imxrt1160 | Family::Imxrt1170 | Family::Imxrt1180 => 0x400,
            Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064 => 0x000,
        }
    }

    /// Indicates a family's support for FlexRAM ECC.
    const fn supports_flexram_ecc(self) -> bool {
        match self {
            Family::Imxrt1160 | Family::Imxrt1170 => true,
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064
            | Family::Imxrt1180 => false,
        }
    }

    /// Indicates a family's support for MECC64.
    const fn supports_mecc64(self) -> bool {
        match self {
            Family::Imxrt1160 | Family::Imxrt1170 => true,
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064 => false,
            // The 1180 could support it, but I'm not adding
            // it right now. The MCU is a little different,
            // and I haven't done my comparison to see if this
            // is one of those things that greatly varies.
            Family::Imxrt1180 => false,
        }
    }

    /// Computes the OCRAM region.
    ///
    /// This tries to select the largest, contiguous OCRAM region. This
    /// may consider FlexRAM, dedicated OCRAM regions, and unused ECC regions.
    const fn ocram_region(
        self,
        ocram_banks: usize,
        flexram_ecc: FlexRamEcc,
        mecc64: Mecc64,
    ) -> MemoryRegion {
        // Expected to be checked elsewhere with a better UX.
        assert!(flexram_ecc.is_disable() || self.supports_flexram_ecc());
        assert!(mecc64.is_disable() || self.supports_mecc64());

        let ocram_start: usize = match self {
            // OCRAM1, or 256 KiB offset from the OCRAM M4 backdoor.
            //
            // This starting address works no matter the ECC combinations.
            // If ECC is enabled, we'll truncate the size.
            Family::Imxrt1170 => 0x2024_0000,
            Family::Imxrt1160 => {
                match (flexram_ecc, mecc64) {
                    // Using the alias regions, assuming ECC is disabled.
                    // The two alias regions, plus the ECC region, provide
                    // the *contiguous* 256 KiB of dedicated OCRAM.
                    //
                    // If the FlexRAM ECC is enabled, we can still use this
                    // region for the dedicated OCRAM allocation. We just can't
                    // treat all OCRAM as contiguous.
                    (FlexRamEcc::Disable | FlexRamEcc::Enable, Mecc64::Disable) => 0x2034_0000,
                    // The MECC64 ECC is right in the middle of the FlexRAM
                    // region. Instead, use the OCRAM1 alias region beneath
                    // the "real" OCRAM2.
                    //
                    // Same as above: if FlexRAM ECC is enabled, we're not contiguous.
                    (FlexRamEcc::Disable | FlexRamEcc::Enable, Mecc64::Enable) => {
                        0x202C_0000 - 64 * 1024
                    }
                }
            }
            // Skip the first 16 KiB, "cannot be safely used by application images".
            Family::Imxrt1180 => 0x2048_4000,
            // Either starts the FlexRAM OCRAM banks, or the
            // dedicated OCRAM regions (for supported devices).
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064 => 0x2020_0000,
        };

        let dedicated_ocram_size: usize = match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050 => 0,
            Family::Imxrt1060 | Family::Imxrt1064 => 512 * 1024,
            Family::Imxrt1160 => {
                // OCRAM1 and OCRAM2 are always 64KiB.
                let dedicated_ocram = 2 * 64 * 1024;
                // Possibly available, but only if
                // we're not using any ECC.
                let opt_ocram_m7_ecc =
                    128 * 1024 * (flexram_ecc.is_disable() & mecc64.is_disable()) as usize;
                dedicated_ocram + opt_ocram_m7_ecc
            }
            // - Two dedicated OCRAMs
            // - Two dedicated OCRAM ECC regions that aren't used for ECC
            // - One FlexRAM OCRAM ECC region that's strictly OCRAM, without ECC
            Family::Imxrt1170 => {
                // Two dedicated OCRAMs.
                let dedicated_ocram = 2 * 512 * 1024;
                // Two dedicated OCRAM ECC regions that may be available.
                let opt_mecc64 = 2 * 64 * 1024 * (mecc64.is_disable()) as usize;
                // One FlexRAM ECC region. We can only reach this if we can reach
                // through the MECC64 region.
                let opt_flexram_ecc =
                    128 * 1024 * (flexram_ecc.is_disable() & mecc64.is_disable()) as usize;
                dedicated_ocram + opt_mecc64 + opt_flexram_ecc
            }
            // OCRAM1 (512k), OCRAM2 (256k), 16k reserved as a ROM patch area
            Family::Imxrt1180 => (512 + 256 - 16) * 1024,
        };

        let flexram_size = ocram_banks * self.flexram_bank_size();
        let flexram_size = match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064
            | Family::Imxrt1180 => flexram_size,
            Family::Imxrt1160 => match (flexram_ecc, mecc64) {
                // We can bridge dedicated OCRAM to FlexRAM OCRAM only
                // when none of the ECC regions are used for ECC RAM.
                (FlexRamEcc::Disable, Mecc64::Disable) => flexram_size,
                // Once either / both are enabled, the ECC regions partition
                // the FlexRAM from the dedicated OCRAM. With this in mind,
                // assume nothing contributes from FlexRAM. Users can tune their
                // FlexRAM banks to minimize this loss.
                (FlexRamEcc::Disable, Mecc64::Enable)
                | (FlexRamEcc::Enable, Mecc64::Disable)
                | (FlexRamEcc::Enable, Mecc64::Enable) => 0,
            },
            Family::Imxrt1170 => match (flexram_ecc, mecc64) {
                // See 1160 notes. Same apply here.
                (FlexRamEcc::Disable, Mecc64::Disable) => flexram_size,
                (FlexRamEcc::Disable, Mecc64::Enable)
                | (FlexRamEcc::Enable, Mecc64::Disable)
                | (FlexRamEcc::Enable, Mecc64::Enable) => 0,
            },
        };

        MemoryRegion {
            address: ocram_start..ocram_start + flexram_size + dedicated_ocram_size,
            read: true,
            write: true,
            exec: true,
        }
    }

    /// Returns the default FlexRAM bank allocations for this chip.
    ///
    /// The default values represent the all-zero fuse values. However,
    /// the layout is an implementation detail.
    pub fn default_flexram_banks(self) -> FlexRamBanks {
        match self {
            Family::Imxrt1010 | Family::Imxrt1015 => FlexRamBanks {
                ocram: 2,
                itcm: 1,
                dtcm: 1,
            },
            Family::Imxrt1020 => FlexRamBanks {
                ocram: 4,
                itcm: 2,
                dtcm: 2,
            },
            Family::Imxrt1040 | Family::Imxrt1050 | Family::Imxrt1060 | Family::Imxrt1064 => {
                FlexRamBanks {
                    ocram: 8,
                    itcm: 4,
                    dtcm: 4,
                }
            }
            Family::Imxrt1160 | Family::Imxrt1170 => FlexRamBanks {
                ocram: 0,
                itcm: 8,
                dtcm: 8,
            },
            Family::Imxrt1180 => FlexRamBanks {
                ocram: 0,
                itcm: 1,
                dtcm: 1,
            },
        }
    }

    /// Returns the default FlexRAM bank layout for this chip.
    ///
    /// The default values represent the all-zero fuse values.
    /// See AN12077 for details.
    pub fn default_flexram_layout(self) -> FlexRamLayout {
        FlexRamLayout(match self {
            Family::Imxrt1010 | Family::Imxrt1015 => vec![
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Dtcm,
                FlexRamKind::Itcm,
            ],
            Family::Imxrt1020 => vec![
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
            ],
            // 1040 layout described in table 22-9 of the RM.
            // It's not convered in AN12077.
            Family::Imxrt1040 | Family::Imxrt1050 | Family::Imxrt1060 | Family::Imxrt1064 => vec![
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
                FlexRamKind::Ocram,
            ],
            Family::Imxrt1160 | Family::Imxrt1170 => vec![
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Dtcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
                FlexRamKind::Itcm,
            ],
            // Layout doesn't matter; we only have three
            // configurations.
            Family::Imxrt1180 => vec![FlexRamKind::Itcm, FlexRamKind::Dtcm],
        })
    }

    /// Computes the size of a TCM region, in bytes.
    ///
    /// `banks` is how many (FlexRAM, configurable) banks are allocated.
    const fn tcm_size(self, banks: usize, core: Core) -> usize {
        match core {
            Core::Primary => self.flexram_bank_size() * banks,
            Core::Secondary => match self {
                Family::Imxrt1160 | Family::Imxrt1170 => 128 * 1024,
                Family::Imxrt1180 => 256 * 1024,
                Family::Imxrt1010
                | Family::Imxrt1015
                | Family::Imxrt1020
                | Family::Imxrt1040
                | Family::Imxrt1050
                | Family::Imxrt1060
                | Family::Imxrt1064 => unreachable!(),
            },
        }
    }

    /// Returns the DTCM memory region.
    const fn dtcm_region(self, dtcm_banks: usize, core: Core) -> MemoryRegion {
        let start = 0x2000_0000;
        MemoryRegion {
            address: start..start + self.tcm_size(dtcm_banks, core),
            read: true,
            write: true,
            exec: true,
        }
    }

    /// Returns the ITCM memory region.
    fn itcm_region(self, itcm_banks: usize, core: Core) -> MemoryRegion {
        let itcm_size = self.tcm_size(itcm_banks, core);
        let itcm_start = match self {
            Family::Imxrt1010
            | Family::Imxrt1015
            | Family::Imxrt1020
            | Family::Imxrt1040
            | Family::Imxrt1050
            | Family::Imxrt1060
            | Family::Imxrt1064
            | Family::Imxrt1160
            | Family::Imxrt1170 => match core {
                Core::Primary => 0x0000_0000,
                Core::Secondary => 0x1FFE_0000,
            },
            Family::Imxrt1180 => match core {
                Core::Primary => 0x10000000 - itcm_size,
                Core::Secondary => 0x0000_0000,
            },
        };

        let mut address = itcm_start..itcm_start + itcm_size;
        // Establish a 32 byte region for NULL pointers,
        // sized for the smallest MPU region. We only
        // need this if we hit address zero.
        address.start = address.start.max(32);

        MemoryRegion {
            address,
            read: true,
            write: true,
            exec: true,
        }
    }
}

/// If you're adding a new MCU family, you probably
/// don't need to change these methods.
impl Family {
    /// Returns the starting address for the given `flexspi` instance.
    ///
    /// If a FlexSPI instance isn't available for this family, the return
    /// is `None`. Otherwise, the return is the starting address in the
    /// MCU's memory map.
    ///
    /// ```
    /// use imxrt_rt::{Family::*, FlexSpi::*};
    ///
    /// assert_eq!(Imxrt1060.flexspi_start_addr(FlexSpi1), Some(0x6000_0000));
    /// assert!(Imxrt1010.flexspi_start_addr(FlexSpi2).is_none());
    /// ```
    pub fn flexspi_start_addr(self, flexspi: FlexSpi) -> Option<u32> {
        flexspi.start_address(self)
    }

    /// Returns the OCRAM memory capacity available for this family.
    ///
    /// This varies as you change FlexRAM layouts and enable ECC. It represents
    /// the capacity, or maximum number of bytes, that _could_ be allocated in
    /// OCRAM.
    ///
    /// # Panics
    ///
    /// Panics if ECC RAM is active yet unsupported by the chip family.
    pub fn ocram_memory_capacity(
        &self,
        layout: &FlexRamLayout,
        flexram_ecc: FlexRamEcc,
        mecc64: Mecc64,
    ) -> Range<usize> {
        self.ocram_region(layout.ocram_banks(), flexram_ecc, mecc64)
            .address
    }
}

/// FlexRAM bank allocations.
///
/// Depending on your device, you may need a non-zero number of
/// OCRAM banks to support the boot ROM. Consult your processor's
/// reference manual for more information.
///
/// You should keep the sum of all banks below or equal to the
/// total number of banks supported by your device. Unallocated memory
/// banks are disabled.
///
/// Banks are typically 32KiB large.
///
/// If you need to control the _layout_, or assignment, of FlexRAM
/// banks, you should define your own [`FlexRamLayout`]
/// and use [`flexram_layout`](RuntimeBuilder::flexram_layout) to
/// set the layout. If you use this to select the bank counts, the
/// builder applies an unspecified layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlexRamBanks {
    /// How many banks are allocated for OCRAM?
    ///
    /// This may need to be non-zero to support the boot ROM.
    /// Consult your reference manual.
    ///
    /// Note: these are FlexRAM OCRAM banks. Do not include any banks
    /// that would represent dedicated OCRAM; the runtime implementation
    /// allocates those automatically. In fact, if your chip includes
    /// dedicated OCRAM, you may set this to zero in order to maximize
    /// DTCM and ITCM utilization.
    pub ocram: usize,
    /// How many banks are allocated for ITCM?
    pub itcm: usize,
    /// How many banks are allocated for DTCM?
    pub dtcm: usize,
}

impl FlexRamBanks {
    /// Convert the banks into some kind of FlexRAM bank layout.
    pub fn to_flexram_layout(self) -> FlexRamLayout {
        let mut layout = Vec::with_capacity(self.ocram + self.dtcm + self.itcm);
        for _ in 0..self.ocram {
            layout.push(FlexRamKind::Ocram);
        }
        for _ in 0..self.dtcm {
            layout.push(FlexRamKind::Dtcm);
        }
        for _ in 0..self.itcm {
            layout.push(FlexRamKind::Itcm);
        }
        FlexRamLayout(layout)
    }
}

/// Describes how a FlexRAM bank is being used.
///
/// These are the elements of a "layout," represented
/// by [`FlexRamLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FlexRamKind {
    /// It's not used at all.
    Unused = 0,
    /// This bank is an OCRAM bank.
    ///
    /// Remember that these are FlexRAM banks, not dedicated
    /// OCRAM banks.
    Ocram = 1,
    /// This is a DTCM bank.
    Dtcm = 2,
    /// This is an ITCM bank.
    Itcm = 3,
}

/// Organization of FlexRAM banks.
///
/// You may construct these from any iterator of [`FlexRamKind`].
/// The runtime allocates banks in iteration order.
///
/// ```
/// use imxrt_rt::{FlexRamLayout, FlexRamKind::*};
///
/// let my_layout = FlexRamLayout::from_iter([Itcm, Itcm, Dtcm, Dtcm, Ocram, Ocram]);
/// ```
///
/// Use [`Family::default_flexram_layout`] to acquire your family's default layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlexRamLayout(Vec<FlexRamKind>);
impl FlexRamLayout {
    /// Count how may RAM kinds there are in this layout.
    #[must_use]
    fn layout_count_of(&self, kind: FlexRamKind) -> usize {
        self.0.iter().filter(|k| **k == kind).count()
    }

    /// Returns the total number of banks.
    #[must_use]
    fn len(&self) -> usize {
        self.0.len()
    }

    /// Counts the OCRAM banks.
    #[must_use]
    fn ocram_banks(&self) -> usize {
        self.layout_count_of(FlexRamKind::Ocram)
    }

    /// Counts the ITCM banks.
    #[must_use]
    fn itcm_banks(&self) -> usize {
        self.layout_count_of(FlexRamKind::Itcm)
    }

    /// Counts the DTCM banks.
    #[must_use]
    fn dtcm_banks(&self) -> usize {
        self.layout_count_of(FlexRamKind::Dtcm)
    }

    /// Returns an iterator over the FlexRAM bank kinds, in order.
    fn iter(&self) -> impl Iterator<Item = &FlexRamKind> {
        self.0.iter()
    }
}
impl FromIterator<FlexRamKind> for FlexRamLayout {
    fn from_iter<I: IntoIterator<Item = FlexRamKind>>(iter: I) -> Self {
        Self(Vec::from_iter(iter))
    }
}

/// Produce the `u32` describing the FlexRAM configuration
/// for the MCU.
fn flexram_config(family: Family, layout: &FlexRamLayout) -> u32 {
    assert!(
        layout.len() <= family.flexram_bank_count(),
        "FlexRAM layout contains too many banks for {family:?}"
    );

    if family == Family::Imxrt1180 {
        let itcm_count = layout.itcm_banks();
        let dtcm_count = layout.dtcm_banks();
        let ocram_count = layout.ocram_banks();
        let tcm_size = match (itcm_count, dtcm_count, ocram_count) {
            (1, 1, 0) => 0b00_u32,
            (2, 0, 0) => 0b01,
            (0, 2, 0) => 0b10,
            _ => panic!("Unsupported FlexRAM configuration"),
        };
        tcm_size << 3
    } else {
        let mut mask = 0;
        let mut shift = 0;
        for kind in layout.iter() {
            mask |= (*kind as u32) << shift;
            shift += 2;
        }
        mask
    }
}

/// A memory region.
///
/// The region has no name. Nevertheless, you can use its `Display`
/// implementation to write it into a linker script.
#[derive(Clone, PartialEq, Eq)]
struct MemoryRegion {
    /// Address range.
    address: Range<usize>,
    /// Has read access.
    read: bool,
    /// Has write access.
    write: bool,
    /// Is executable.
    exec: bool,
}

impl MemoryRegion {
    /// Returns the size of the memory range, in bytes.
    #[must_use]
    fn len(&self) -> usize {
        self.address.len()
    }

    /// Returns the starting address of the memory range.
    #[must_use]
    fn start(&self) -> usize {
        self.address.start
    }

    /// Indicates if this memory range is empty.
    #[must_use]
    fn is_empty(&self) -> bool {
        self.address.is_empty()
    }

    fn bounded(self, bounds: &MemoryBounds) -> Self {
        Self {
            address: into_subrange(&self.address, &*bounds.0),
            ..self
        }
    }
}

impl std::fmt::Display for MemoryRegion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write;

        f.write_char('(')?;
        f.write_char(if self.read { 'R' } else { ' ' })?;
        f.write_char(if self.write { 'W' } else { ' ' })?;
        f.write_char(if self.exec { 'X' } else { ' ' })?;
        f.write_char(')')?;

        write!(
            f,
            " : ORIGIN = {:#X}, LENGTH = {:#X}",
            self.start(),
            self.len()
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{Core, FlexRamEcc, Mecc64, Memory, host::into_subrange};

    use super::{Family, FlexRamBanks, RuntimeBuilder};
    use std::{error, io};

    const MOST_FAMILIES: &[Family] = &[
        Family::Imxrt1010,
        Family::Imxrt1015,
        Family::Imxrt1020,
        Family::Imxrt1040,
        Family::Imxrt1050,
        Family::Imxrt1060,
        Family::Imxrt1064,
        Family::Imxrt1160,
        Family::Imxrt1170,
        // Imxrt1180 wasn't ever tested here.
    ];
    type Error = Box<dyn error::Error>;

    #[test]
    fn flexram_config() {
        /// Testing table of banks and expected configuration mask.
        #[allow(clippy::unusual_byte_groupings)] // Spacing delimits ITCM / DTCM / OCRAM banks.
        const TABLE: &[(FlexRamBanks, u32)] = &[
            (
                FlexRamBanks {
                    ocram: 16,
                    dtcm: 0,
                    itcm: 0,
                },
                0x55555555,
            ),
            (
                FlexRamBanks {
                    ocram: 0,
                    dtcm: 16,
                    itcm: 0,
                },
                0xAAAAAAAA,
            ),
            (
                FlexRamBanks {
                    ocram: 0,
                    dtcm: 0,
                    itcm: 16,
                },
                0xFFFFFFFF,
            ),
            (
                FlexRamBanks {
                    ocram: 0,
                    dtcm: 0,
                    itcm: 0,
                },
                0,
            ),
            (
                FlexRamBanks {
                    ocram: 1,
                    dtcm: 1,
                    itcm: 1,
                },
                0b11_10_01,
            ),
            (
                FlexRamBanks {
                    ocram: 3,
                    dtcm: 3,
                    itcm: 3,
                },
                0b111111_101010_010101,
            ),
            (
                FlexRamBanks {
                    ocram: 5,
                    dtcm: 5,
                    itcm: 5,
                },
                0b1111111111_1010101010_0101010101,
            ),
            (
                FlexRamBanks {
                    ocram: 1,
                    dtcm: 1,
                    itcm: 14,
                },
                0b1111111111111111111111111111_10_01,
            ),
            (
                FlexRamBanks {
                    ocram: 1,
                    dtcm: 14,
                    itcm: 1,
                },
                0b11_1010101010101010101010101010_01,
            ),
            (
                FlexRamBanks {
                    ocram: 14,
                    dtcm: 1,
                    itcm: 1,
                },
                0b11_10_0101010101010101010101010101,
            ),
        ];

        for (banks, expected) in TABLE {
            // Select a family that has all 16 banks available.
            let actual = super::flexram_config(Family::Imxrt1170, &banks.to_flexram_layout());
            assert!(
                actual == *expected,
                "\nActual:   {actual:#034b}\nExpected: {expected:#034b}\nBanks: {banks:?}"
            );
        }
    }

    #[test]
    fn runtime_builder_default_from_flexspi() -> Result<(), Error> {
        for family in MOST_FAMILIES {
            RuntimeBuilder::from_flexspi(*family, 16 * 1024 * 1024)
                .write_linker_script(&mut io::sink())?;
        }
        Ok(())
    }

    /// Strange but currently allowed.
    #[test]
    fn runtime_builder_from_flexspi_no_flash() -> Result<(), Error> {
        RuntimeBuilder::from_flexspi(Family::Imxrt1060, 0).write_linker_script(&mut io::sink())
    }

    #[test]
    fn runtime_builder_too_many_flexram_banks() {
        let banks = FlexRamBanks {
            itcm: 32,
            dtcm: 32,
            ocram: 32,
        };
        for family in MOST_FAMILIES {
            let res = RuntimeBuilder::from_flexspi(*family, 16 * 1024)
                .flexram_banks(banks)
                .write_linker_script(&mut io::sink());
            assert!(res.is_err(), "{family:?}");
        }
    }

    #[test]
    fn runtime_builder_invalid_flash_section() {
        type Placer = fn(&mut RuntimeBuilder) -> &mut RuntimeBuilder;
        macro_rules! placement {
            ($section:ident) => {
                (|bldr| bldr.$section(Memory::Flash), stringify!($section))
            };
        }
        let placements: &[(Placer, &'static str)] = &[
            placement!(data),
            placement!(vectors),
            placement!(bss),
            placement!(uninit),
            placement!(stack),
            placement!(heap),
        ];

        for family in MOST_FAMILIES {
            for placement in placements {
                let mut bldr = RuntimeBuilder::from_flexspi(*family, 16 * 1024);
                placement.0(&mut bldr);
                let res = bldr.write_linker_script(&mut io::sink());
                assert!(res.is_err(), "{:?}, section: {}", family, placement.1);
            }
        }
    }

    #[test]
    fn dtcm_region() {
        for family in MOST_FAMILIES {
            for dtcm_banks in 0..=family.flexram_bank_count() {
                let dtcm = family.dtcm_region(dtcm_banks, Core::Primary);
                assert_eq!(dtcm.start(), 0x2000_0000);
                assert_eq!(dtcm.len(), 32 * 1024 * dtcm_banks);
            }
        }

        let family = Family::Imxrt1180;
        for dtcm_banks in 0..=family.flexram_bank_count() {
            let dtcm = family.dtcm_region(dtcm_banks, Core::Primary);
            assert_eq!(dtcm.start(), 0x2000_0000);
            assert_eq!(dtcm.len(), 128 * 1024 * dtcm_banks);
        }
    }

    #[test]
    fn itcm_region() {
        // Most parts have an ITCM that could touch address 0.
        // However, the implementation reserves an MPU region
        // at address 0.
        for family in MOST_FAMILIES {
            for itcm_banks in 0..=family.flexram_bank_count() {
                let itcm = family.itcm_region(itcm_banks, Core::Primary);
                assert_eq!(itcm.start(), 32);
                assert_eq!(itcm.len(), (32 * 1024 * itcm_banks).saturating_sub(32));
            }
        }

        // The 1180's ITCM never touches address 0 when the ITCM banks
        // are properly configured.
        let family = Family::Imxrt1180;
        for itcm_banks in 0..=family.flexram_bank_count() {
            let itcm = family.itcm_region(itcm_banks, Core::Primary);
            assert_ne!(itcm.start(), 0);
            assert_eq!(itcm.len(), 128 * 1024 * itcm_banks);
        }
    }

    #[test]
    fn default_flexram_layouts() {
        let cases = [
            (Family::Imxrt1010, 0b11100101),
            (Family::Imxrt1015, 0b11100101),
            (Family::Imxrt1020, 0b0101111110100101),
            (Family::Imxrt1040, 0b01010101101011111111101001010101),
            (Family::Imxrt1050, 0b01010101101011111111101001010101),
            (Family::Imxrt1060, 0b01010101101011111111101001010101),
            (Family::Imxrt1064, 0b01010101101011111111101001010101),
            (Family::Imxrt1160, 0b11111111101010101111111110101010),
            (Family::Imxrt1170, 0b11111111101010101111111110101010),
            (Family::Imxrt1180, 0b00),
        ];
        for (family, expected) in cases {
            let layout = family.default_flexram_layout();
            let actual = super::flexram_config(family, &layout);
            assert_eq!(
                actual, expected,
                "{family:?} {actual:#010X} {expected:#010X}"
            );
        }
    }

    #[test]
    fn ocram_region() {
        let cases = [
            (Family::Imxrt1010, 0x2020_0000, 64),
            (Family::Imxrt1015, 0x2020_0000, 64),
            (Family::Imxrt1020, 0x2020_0000, 128),
            (Family::Imxrt1040, 0x2020_0000, 256),
            (Family::Imxrt1050, 0x2020_0000, 256),
            (Family::Imxrt1060, 0x2020_0000, 256 + 512),
            (Family::Imxrt1160, 0x2034_0000, 64 * 2 + 128),
            (Family::Imxrt1170, 0x2024_0000, 64 * 2 + 512 * 2 + 128),
            // 1180 tested separately.
        ];

        for (family, ocram_start, ocram_size_kib) in cases {
            let default_banks = family.default_flexram_banks();

            let ocram_size = ocram_size_kib * 1024;
            let ocram =
                family.ocram_region(default_banks.ocram, FlexRamEcc::Disable, Mecc64::Disable);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);

            // Add an OCRAM bank.
            let ocram_size = ocram_size_kib * 1024 + 32 * 1024;
            let ocram = family.ocram_region(
                default_banks.ocram + 1,
                FlexRamEcc::Disable,
                Mecc64::Disable,
            );
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);

            // Take away an OCRAM bank. Show a smaller size.
            if default_banks.ocram > 0 {
                let ocram_size = ocram_size_kib * 1024 - 32 * 1024;
                let ocram = family.ocram_region(
                    default_banks.ocram - 1,
                    FlexRamEcc::Disable,
                    Mecc64::Disable,
                );
                assert_eq!(ocram.start(), ocram_start);
                assert_eq!(ocram.len(), ocram_size);
            }
        }
    }

    /// Can't resize OCRAM on this part.
    #[test]
    fn ocram_region_1180() {
        let cases = [(Family::Imxrt1180, 0x2048_4000, 512 + 256 - 16)];

        for (family, ocram_start, ocram_size_kib) in cases {
            let ocram_size = ocram_size_kib * 1024;
            let ocram = family.ocram_region(0, FlexRamEcc::Disable, Mecc64::Disable);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);
        }
    }

    #[test]
    fn ecc_ram_1160() {
        let family = Family::Imxrt1160;

        let cases = [
            // Disable, Disable test covered in general OCRAM start/size test.
            (FlexRamEcc::Disable, Mecc64::Enable, 0x202B_0000, 128),
            (FlexRamEcc::Enable, Mecc64::Disable, 0x2034_0000, 128),
            (FlexRamEcc::Enable, Mecc64::Enable, 0x202B_0000, 128),
        ];

        for (flexram_ecc, mecc64, ocram_start, ocram_size_kib) in cases {
            let default_banks = family.default_flexram_banks();

            let ocram_size = ocram_size_kib * 1024;
            let ocram = family.ocram_region(default_banks.ocram, flexram_ecc, mecc64);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);

            // Even if we add an OCRAM bank, we can't connect the memory
            // regions. The size is the dedicated OCRAM region.
            let ocram = family.ocram_region(default_banks.ocram + 1, flexram_ecc, mecc64);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);
        }
    }

    #[test]
    fn ecc_ram_1170() {
        let family = Family::Imxrt1170;

        let cases = [
            // Disable, Disable test covered in general OCRAM start/size test.
            (FlexRamEcc::Disable, Mecc64::Enable, 0x2024_0000, 2 * 512),
            (
                FlexRamEcc::Enable,
                Mecc64::Disable,
                0x2024_0000,
                2 * 512 + 64 * 2,
            ),
            (FlexRamEcc::Enable, Mecc64::Enable, 0x2024_0000, 2 * 512),
        ];

        for (flexram_ecc, mecc64, ocram_start, ocram_size_kib) in cases {
            let default_banks = family.default_flexram_banks();

            let ocram_size = ocram_size_kib * 1024;
            let ocram = family.ocram_region(default_banks.ocram, flexram_ecc, mecc64);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);

            // Even if we add an OCRAM bank, we can't connect the memory
            // regions. The size is the dedicated OCRAM region.
            let ocram = family.ocram_region(default_banks.ocram + 1, flexram_ecc, mecc64);
            assert_eq!(ocram.start(), ocram_start);
            assert_eq!(ocram.len(), ocram_size);
        }
    }

    #[test]
    fn ecc_ram_unsuppored() {
        let families = [
            Family::Imxrt1010,
            Family::Imxrt1015,
            Family::Imxrt1020,
            Family::Imxrt1040,
            Family::Imxrt1050,
            Family::Imxrt1060,
            Family::Imxrt1064,
            Family::Imxrt1180,
        ];

        for family in families {
            RuntimeBuilder::from_ram(family)
                .write_linker_script(&mut io::sink())
                .unwrap();

            assert!(
                RuntimeBuilder::from_ram(family)
                    .flexram_ecc(FlexRamEcc::Enable)
                    .write_linker_script(&mut io::sink())
                    .is_err()
            );

            assert!(
                RuntimeBuilder::from_ram(family)
                    .mecc64(Mecc64::Enable)
                    .write_linker_script(&mut io::sink())
                    .is_err()
            );
        }
    }

    #[test]
    fn into_subrange_works() {
        let range = 5_usize..10;

        assert_eq!(into_subrange(&range, &range), range);
        assert_eq!(into_subrange(&range, &(0..20)), range);
        assert_eq!(into_subrange(&range, &(0..=20)), range);
        assert_eq!(into_subrange(&range, &(..)), range);
        assert_eq!(into_subrange(&range, &(..=usize::MAX)), range);
        assert_eq!(into_subrange(&range, &(..400)), range);
        assert_eq!(into_subrange(&range, &(..=400)), range);
        assert_eq!(into_subrange(&range, &(3..)), range);

        assert_eq!(into_subrange(&range, &(6..8)), 6..8);
        assert_eq!(into_subrange(&range, &(6..=8)), 6..9);

        assert_eq!(into_subrange(&range, &(8..9)), 8..9);
        assert_eq!(into_subrange(&range, &(8..=9)), 8..10);
        assert_eq!(into_subrange(&range, &(8..10)), 8..10);
        assert_eq!(into_subrange(&range, &(8..=10)), 8..10);

        assert_eq!(into_subrange(&range, &(0..7)), 5..7);
        assert_eq!(into_subrange(&range, &(0..=7)), 5..8);

        assert_eq!(into_subrange(&range, &(8..30)), 8..10);
        assert_eq!(into_subrange(&range, &(8..=30)), 8..10);

        // I mostly care that these are empty, but it's helpful
        // to see what specific values it'll produce.
        assert_eq!(into_subrange(&range, &(0..0)), 5..5);
        assert_eq!(into_subrange(&range, &(0..=0)), 5..5);
        assert_eq!(into_subrange(&range, &(0..4)), 5..5);
        assert_eq!(into_subrange(&range, &(0..=4)), 5..5);
        assert_eq!(into_subrange(&range, &(11..20)), 10..10);
        assert_eq!(into_subrange(&range, &(11..=20)), 10..10);
        assert_eq!(into_subrange(&range, &(20..20)), 10..10);
        assert_eq!(into_subrange(&range, &(20..=20)), 10..10);

        struct ExclusiveStartRange(core::ops::Range<usize>);
        impl super::RangeBounds<usize> for ExclusiveStartRange {
            fn start_bound(&self) -> core::ops::Bound<&usize> {
                core::ops::Bound::Excluded(&self.0.start)
            }
            fn end_bound(&self) -> core::ops::Bound<&usize> {
                self.0.end_bound()
            }
        }
        assert_eq!(into_subrange(&range, &ExclusiveStartRange(6..10)), 7..10);
        assert_eq!(into_subrange(&range, &ExclusiveStartRange(6..9)), 7..9);
    }
}
