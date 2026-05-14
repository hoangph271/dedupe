use blake3::Hash;
use clap::Parser;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use walkdir::WalkDir;
use xxhash_rust::xxh3::xxh3_64;

fn main() {
    let cli = Cli::parse();

    let Cli { path, delete } = cli;

    if !path.try_exists().unwrap_or(false) {
        eprintln!("Error: path does not exist");
        std::process::exit(1);
    }

    let path = path.canonicalize().unwrap_or(path);

    if !path.is_dir() {
        eprintln!("Error: path {} is not a directory", path.display());
        std::process::exit(1);
    }

    let mut empty_paths = Vec::new();
    let mut group_by_size: HashMap<u64, Vec<PathBuf>> = std::collections::HashMap::new();

    // Build the group_by_size map
    for entry in WalkDir::new(path) {
        match entry {
            Ok(entry) => match entry.metadata() {
                Ok(metadata) => {
                    let file_len = metadata.len();

                    if file_len == 0 {
                        empty_paths.push(entry);
                        continue;
                    }

                    group_by_size
                        .entry(file_len)
                        .or_default()
                        .push(entry.path().to_path_buf());
                }
                Err(e) => {
                    let path = entry.path().to_string_lossy();
                    eprintln!("Error getting medatada for {}: {}", path, e)
                }
            },
            Err(e) => {
                eprintln!(
                    "Error in WalkDir for {}: {}",
                    e.path()
                        .map(|path| path.to_string_lossy())
                        .unwrap_or_default(),
                    e
                );
            }
        }
    }

    // Retain only groups with more than one path (possible duplicates)
    group_by_size.retain(|_, paths| paths.len() > 1);

    println!(
        "Possible duplicate groups after phase I: {}",
        group_by_size.len()
    );
    // for (size, paths) in group_by_size.iter() {
    //     println!("Size: {} bytes, Count: {}", size, paths.len());

    //     for path in paths {
    //         println!("  - {}", path.display());
    //     }
    // }

    // 4KB is the standard OS page size.
    const CHUNK_SIZE: usize = 1024 * 4;

    let mut group_by_header_hash: HashMap<u64, Vec<PathBuf>> = group_by_size
        .iter()
        .flat_map(|(_, paths)| {
            paths.iter().filter_map(|path| {
                // TODO: Print errors
                match File::open(path) {
                    Ok(mut file) => {
                        let mut buffer = [0u8; CHUNK_SIZE];

                        match file.read_exact(&mut buffer) {
                            Ok(()) => {
                                let hash = xxh3_64(&buffer);
                                Some((hash, path.clone()))
                            }
                            Err(e) => {
                                eprintln!("Failed to read {}: {}", path.display(), e);
                                return None;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("Failed to open {}: {}", path.display(), e);
                        None
                    }
                }
            })
        })
        .fold(std::collections::HashMap::new(), |mut acc, (hash, path)| {
            acc.entry(hash).or_default().push(path);
            acc
        });

    // Retain only groups with more than one path (possible duplicates)
    group_by_header_hash.retain(|_, paths| paths.len() > 1);

    println!(
        "Possible duplicate groups after phase II: {}",
        group_by_header_hash.len()
    );

    let hashed_results: Vec<(Hash, PathBuf)> = group_by_header_hash
        .into_par_iter()
        .flat_map(|(_, paths)| paths)
        .filter_map(|path| match File::open(&path) {
            Ok(mut file) => {
                let mut hasher = blake3::Hasher::new();

                // println!("Hashing file: {}", path.to_string_lossy());

                match hasher.update_reader(&mut file) {
                    Ok(hasher) => {
                        let hash = hasher.finalize();
                        Some((hash, path))
                    }
                    Err(e) => {
                        eprintln!("Failed to read file: {}", e);
                        return None;
                    }
                }
            }
            Err(e) => {
                eprintln!("Failed to open file: {}", e);
                None
            }
        })
        .collect();

    let mut group_by_full_hash: HashMap<Hash, Vec<PathBuf>> = HashMap::new();
    for (hash, path) in hashed_results {
        group_by_full_hash.entry(hash).or_default().push(path);
    }

    group_by_full_hash.retain(|_, paths| paths.len() > 1);

    println!(
        "Duplicate groups after phase III: {}",
        group_by_full_hash.len()
    );

    let mut suggest_to_delete: Vec<PathBuf> = Vec::new();

    for (_, paths) in &group_by_full_hash {
        let mut paths = paths.to_owned();

        paths.sort_by(|p1, p2| {
            p1.file_name()
                .unwrap_or_default()
                .len()
                .cmp(&p2.file_name().unwrap_or_default().len())
        });

        if let Some((_, rest)) = paths.split_first() {
            suggest_to_delete.extend(rest.iter().cloned());
        }
    }

    if suggest_to_delete.is_empty() {
        println!("No duplicates found.");
    } else {
        for path in &suggest_to_delete {
            if delete {
                if let Err(e) = std::fs::remove_file(path) {
                    eprintln!("Error deleting {path:?}: {e}");
                } else {
                    println!("Deleted {path:?}");
                }
            } else {
                println!("Should delete {path:?}");
            }
        }
    }

    // # Deduplication Engine Implementation Plan

    // ## Phase 1: Metadata Extraction and Initial Grouping (O(1) I/O)

    // The objective is to eliminate non-duplicates using filesystem metadata before reading any file content.

    // * [x] **Implement Directory Traversal:** Use standard `std::fs::read_dir` or the `walkdir` crate to recursively enumerate files. Avoid following symlinks to prevent infinite loops.
    // * [x] **Extract Metadata:** For each discovered file, read `std::fs::Metadata`.
    // * [x] **Handle Zero-Byte Files:** Filter out files with `len == 0`. Either ignore them or group them into a dedicated "empty files" bucket, as hashing them is unnecessary.
    // * [ ] **Implement Hardlink Pruning (Unix-specific):** Extract device ID (`dev`) and inode number (`ino`) via `std::os::unix::fs::MetadataExt`. If two paths share the same `(dev, ino)` tuple, they point to the exact same physical data block. Flag them to prevent redundant processing.
    // * [x] **Group by Size:** Construct a `HashMap<u64, Vec<PathBuf>>` mapping file size in bytes to a vector of file paths.
    // * [x] **Prune Unique Sizes:** Retain only the entries in the map where `Vec::len() > 1`. All others are guaranteed unique.

    // ## Phase 2: Partial Hashing (Minimal I/O)

    // The objective is to rapidly discard files of identical size but differing content (e.g., different file formats or headers) by reading only a single memory page.

    // * [x] **Define Chunk Size:** Set a constant for the initial read chunk (e.g., 4096 or 8192 bytes, aligning with standard OS page sizes).
    // * [x] **Read File Headers:** Iterate over the candidate groups from Phase 1. Open each file and read exactly the defined chunk size.
    // * [x] **Compute Partial Hash:** Execute a fast, non-cryptographic hash function (e.g., `xxHash3` via the `xxhash-rust` crate) on the read buffer.
    // * [x] **Sub-group by Partial Hash:** Map the results into a new `HashMap<u64, Vec<PathBuf>>` where the key is the partial hash.
    // * [x] **Prune Unique Partial Hashes:** Retain only entries where `Vec::len() > 1`.

    // ## Phase 3: Full Cryptographic Hashing (High I/O)

    // The objective is to verify the entire file contents for the remaining high-probability candidates.

    // * [x] **Select Hashing Algorithm:** Integrate a highly parallelizable cryptographic hash. `blake3` is recommended over SHA-256 for significantly higher throughput on NVMe storage.
    // * [x] **Stream File Contents:** Open the candidate files and stream their contents through the hasher to maintain a low memory footprint. Do not buffer the entire file into RAM.
    // * [x] **Sub-group by Full Hash:** Map the results into `HashMap<blake3::Hash, Vec<PathBuf>>`.
    // * [x] **Prune Unique Full Hashes:** Retain only entries where `Vec::len() > 1`. These are confirmed duplicate sets.

    // ## Phase 4: Resolution and Execution

    // The objective is to deterministically select the primary file and apply the CLI's dry-run or deletion state.

    // * [ ] **Implement Byte-by-Byte Verification (Optional):** For absolute data integrity before deletion, add a fallback routine that opens two files with matching full hashes and compares them sequentially using a buffered reader.
    // * [ ] **Define Selection Heuristic:** Implement logic to determine the "original" file within a duplicate set.
    // * Sort the `Vec<PathBuf>` by path length (shortest is typically the original).
    // * Use regex matching to identify copy suffixes (e.g., `\(\d+\)` or `_copy`).

    // * [ ] **Integrate Dry-Run Logic:** Map the execution logic strictly to the `delete` flag in the CLI struct.
    // * `false`: Output the operations to `stdout` (e.g., `Target [X] is a duplicate of [Y]`).
    // * `true`: Execute `std::fs::remove_file()` on the identified copies and handle potential permission errors gracefully.
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Cli {
    /// The target folder to scan for duplicates
    #[arg(value_name = "DIR")]
    path: PathBuf,

    /// Delete files with extra suffixes (dry-run by default)
    #[arg(short, long)]
    delete: bool,
}
