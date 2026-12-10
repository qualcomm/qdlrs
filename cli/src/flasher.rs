// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.
use anyhow::{Context, Result, bail};
use programfile::parse_program_xml;
use qdl::types::QdlChan;
use qdl::{find_bootable_part, firehose_set_bootable};

use std::fs::{self};
use std::path::Path;

use crate::programfile;

/// Iterates through program/patch files and executes the instructions therein.
pub(crate) fn run_flash<T: QdlChan>(
    channel: &mut T,
    program_file_paths: Vec<String>,
    patch_file_paths: Vec<String>,
    verbose: bool,
) -> Result<()> {
    // Check if the required files are present
    let file_paths = [&program_file_paths[..], &patch_file_paths[..]].concat();
    if let Some(f) = file_paths.iter().find(|f| !Path::new(f).is_file()) {
        bail!("{} doesn't exist", f);
    }
    let tmp_path_string = match cfg!(target_os = "windows") {
        true => "C:\\Temp\\",
        false => "/tmp/out/",
    };

    let mut bootloader_parts = Vec::new();
    for program_file_path in file_paths {
        let path = Path::new(&program_file_path);
        if !path.is_file() {
            bail!("Program file doesn't exist");
        }

        // Get the program files that we need
        let program_file_dir = path.parent().unwrap();
        let program_file = fs::read(path)
            .with_context(|| format!("Couldn't read program file {}", path.display()))?;
        let xml = xmltree::Element::parse(&program_file[..])
            .with_context(|| format!("Couldn't parse program file {} as XML", path.display()))?;

        // Parse the program/patch XMLs and flash away
        bootloader_parts.extend(parse_program_xml(
            channel,
            &xml,
            program_file_dir,
            Path::new(tmp_path_string), // TODO
            true,                       // TODO
            verbose,
        )?);
    }

    // Mark the correct LUN (or any other kind of physical partition) as
    // bootable. A/B layouts can program a bootloader to more than one, so pick
    // the same one qdl does rather than whichever came last.
    let bootable_part_idx = find_bootable_part(
        bootloader_parts
            .iter()
            .map(|(idx, label)| (*idx, label.as_str())),
    );
    if let Some(bootable_part_idx) = bootable_part_idx {
        println!("Setting partition {} as bootable!", bootable_part_idx);
        firehose_set_bootable(channel, bootable_part_idx)?;
    }

    Ok(())
}
