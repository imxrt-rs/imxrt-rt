use std::{collections::HashSet, env};

fn extract_features() -> HashSet<String> {
    env::vars()
        .map(|(k, _)| k)
        .flat_map(|feat| feat.strip_prefix("CARGO_FEATURE_").map(str::to_lowercase))
        .collect()
}

/// Creates a runtime for a particular family, adjusting whether the image is expected to be boot
/// based on provided features.
fn create_runtime(
    family: imxrt_rt::Family,
    flash_size: usize,
    features: &HashSet<String>,
) -> imxrt_rt::RuntimeBuilder {
    if features.contains("nonboot") | features.contains("secondary") {
        let mut bldr = imxrt_rt::RuntimeBuilder::in_flash(family, flash_size, 256 * 1024);
        bldr.boot_header(features.contains("secondary"));
        bldr
    } else if features.contains("ram") {
        imxrt_rt::RuntimeBuilder::from_ram(family)
    } else {
        imxrt_rt::RuntimeBuilder::from_flexspi(family, flash_size)
    }
}

/// Configures the runtime for a variety of boards.
///
/// Note that some automated tests may check these runtimes. Feel free to change
/// values and observe how they might affect the tests.
fn main() {
    let features = extract_features();
    for feature in features.iter() {
        match feature.as_str() {
            "teensy4" => {
                let family = imxrt_rt::Family::Imxrt1060;
                let flexram_banks = imxrt_rt::FlexRamBanks {
                    ocram: 0,
                    dtcm: 12,
                    itcm: 4,
                };
                let mut ocram_bounds = family.ocram_memory_capacity(
                    &flexram_banks.to_flexram_layout(),
                    imxrt_rt::FlexRamEcc::Disable,
                    imxrt_rt::Mecc64::Disable,
                );
                if cfg!(feature = "__bootrom_reservation") {
                    ocram_bounds.start += 48 * 1024;
                }
                imxrt_rt::RuntimeBuilder::from_flexspi(family, 1984 * 1024)
                    .flexram_banks(flexram_banks)
                    .ocram_bound(ocram_bounds)
                    .heap_size(1024)
                    .text(imxrt_rt::Memory::Flash)
                    .rodata(imxrt_rt::Memory::Dtcm)
                    .data(imxrt_rt::Memory::Dtcm)
                    .bss(imxrt_rt::Memory::Dtcm)
                    .uninit(imxrt_rt::Memory::Dtcm)
                    .stack(imxrt_rt::Memory::Ocram)
                    .stack_size_env_override("THIS_WONT_BE_CONSIDERED")
                    .stack_size_env_override("BOARD_STACK")
                    .heap_size_env_override("BOARD_HEAP")
                    .build()
                    .unwrap()
            }
            "imxrt1010evk" if features.contains("ram") => {
                imxrt_rt::RuntimeBuilder::from_ram(imxrt_rt::Family::Imxrt1010)
                    .heap_size(1024)
                    .build()
                    .unwrap();
            }
            "imxrt1010evk" => imxrt_rt::RuntimeBuilder::from_flexspi(
                imxrt_rt::Family::Imxrt1010,
                16 * 1024 * 1024,
            )
            .heap_size(1024)
            .rodata(imxrt_rt::Memory::Flash)
            .stack_size_env_override("BOARD_STACK")
            .heap_size_env_override("BOARD_HEAP")
            .build()
            .unwrap(),
            "imxrt1170evk_cm7" => {
                create_runtime(imxrt_rt::Family::Imxrt1170, 256 * 1024, &features)
                    .rodata(imxrt_rt::Memory::Dtcm)
                    .stack_size_env_override("BOARD_STACK")
                    .heap_size_env_override("BOARD_HEAP")
                    .flexram_ecc(imxrt_rt::FlexRamEcc::Enable)
                    .mecc64(imxrt_rt::Mecc64::Enable)
                    .build()
                    .unwrap()
            }
            "imxrt1170evk_cm4" => imxrt_rt::RuntimeBuilder::in_flash(
                imxrt_rt::Family::Imxrt1170,
                256 * 1024,
                87 * 1024,
            )
            .core(imxrt_rt::Core::Secondary)
            .text(imxrt_rt::Memory::Itcm)
            .rodata(imxrt_rt::Memory::Dtcm)
            .data(imxrt_rt::Memory::Dtcm)
            .vectors(imxrt_rt::Memory::Dtcm)
            .bss(imxrt_rt::Memory::Dtcm)
            .uninit(imxrt_rt::Memory::Dtcm)
            .stack(imxrt_rt::Memory::Dtcm)
            .heap(imxrt_rt::Memory::Ocram)
            .heap_size(2 * 1024)
            .ocram_bound(0x202C_0000..)
            .build()
            .unwrap(),
            _ => continue,
        }
        break;
    }
}
