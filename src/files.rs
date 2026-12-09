//! Files and folders, found through Spotlight: the index macOS keeps of this
//! Mac. Nothing is read from disk here and no file is opened, so no permission
//! is needed; what Spotlight is told not to index is not found.

use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSString};
use std::ffi::c_void;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kMDItemPath: *const c_void;
    static kMDItemFSName: *const c_void;
    fn MDItemCopyAttribute(item: *const c_void, name: *const c_void) -> *mut c_void;
    fn MDQueryGetResultAtIndex(query: *mut c_void, index: isize) -> *const c_void;
    static kMDItemContentType: *const c_void;
    static kMDItemLastUsedDate: *const c_void;
    static kMDItemFSContentChangeDate: *const c_void;
    fn MDQueryCreate(allocator: *const c_void, query: *const c_void, values: *const c_void, sorting: *const c_void) -> *mut c_void;
    fn MDQuerySetMaxCount(query: *mut c_void, count: isize);
    fn MDQueryExecute(query: *mut c_void, options: usize) -> u8;
    fn MDQueryGetResultCount(query: *mut c_void) -> isize;
    fn MDQueryGetAttributeValueOfResultAtIndex(query: *mut c_void, name: *const c_void, index: isize) -> *const c_void;
    fn CFDateGetAbsoluteTime(date: *const c_void) -> f64;
    fn CFRelease(object: *mut c_void);
}

/// How many files Spotlight may gather for one query, and how many of them are shown.
const GATHERED: isize = 1500;
const SHOWN: usize = 30;
/// How many of the gathered files are looked at more closely, at a tenth of a millisecond each.
const WEIGHED: usize = 300;

pub struct Found {
    pub name: String,   // the file's name
    pub path: String,
    pub folder: String, // where it is, with the home folder as `~`
    pub kind: String,   // its content type, such as "com.adobe.pdf": picks the icon
}

/// A string the query gathered for its result number `index`.
fn string(search: *mut c_void, name: *const c_void, index: isize) -> Option<String> {
    // SAFETY: the attributes asked for are strings or missing, and belong to the query, which outlives this.
    let value = unsafe { MDQueryGetAttributeValueOfResultAtIndex(search, name, index).cast::<NSString>().as_ref() }?;
    Some(value.to_string())
}

/// A date the query gathered for its result number `index`, in seconds.
fn date(search: *mut c_void, name: *const c_void, index: isize) -> Option<f64> {
    // SAFETY: the attributes asked for are dates or missing.
    unsafe {
        let value = MDQueryGetAttributeValueOfResultAtIndex(search, name, index);
        (!value.is_null()).then(|| CFDateGetAbsoluteTime(value))
    }
}

/// Whether a file is one of the many that programs keep for themselves: inside a hidden
/// folder, a Library, an app or a package of code. Those are found, but listed last.
fn buried(path: &str, home: &str) -> bool {
    let inside = path.strip_prefix(home).unwrap_or(path);
    let system = ["/Library/", "/System/", "/usr/", "/private/", "/opt/", "/bin/", "/sbin/"].iter().any(|start| inside.starts_with(start));
    let folders = inside.rsplit_once('/').map_or("", |split| split.0);
    system || folders.split('/').any(|folder| folder.starts_with('.') || ["node_modules", "target", "DerivedData", "__pycache__", "Pods", "venv"].contains(&folder) || [".app", ".framework", ".bundle", ".photoslibrary"].iter().any(|end| folder.ends_with(end)))
}

/// The folder a file is in, as it is shown: "~" stands for the user's own.
pub fn folder(path: &str) -> String {
    let (folder, home) = (path.rsplit_once('/').map_or("", |split| split.0), std::env::var("HOME").unwrap_or_default());
    match folder.strip_prefix(&home) {
        Some(inside) if !home.is_empty() => format!("~{inside}"),
        _ => folder.to_string(),
    }
}

/// The files and folders whose names contain every word of `text`: names that start
/// with `text` before the others, then those that contain it just as typed (Spotlight
/// also finds "far-birch" for "farb"), the most recently used first, and those buried in a
/// program's own folders after those in plain sight. Asks Spotlight and waits for its
/// answer, which takes from tens to hundreds of milliseconds: not for the main thread.
pub fn search(text: &str) -> Vec<Found> {
    let words: Vec<String> = text.split_whitespace().map(|word| word.replace(['\\', '"', '\'', '*'], "")).filter(|word| !word.is_empty()).collect();
    if words.iter().map(String::len).sum::<usize>() < 2 {
        return Vec::new(); // one letter matches half the disk
    }
    // Names that contain each word, whatever the case and the accents. Apps are listed
    // already; what the system files away for itself is of no interest.
    let mut query: String = words.iter().map(|word| format!("kMDItemDisplayName == \"*{word}*\"cd && ")).collect();
    query.push_str("kMDItemSupportFileType != \"MDSystemFile\" && kMDItemContentType != \"com.apple.application-bundle\"");
    let home = std::env::var("HOME").unwrap_or_default();
    let lower = text.trim().to_lowercase();
    let mut found = Vec::new();
    // SAFETY: Spotlight's C interface, used as documented: strings and arrays are passed as their
    // Core Foundation twins, and the query is released once, after the last look at what it found.
    unsafe {
        // Asked for along with the search, these come in one go. Anything else costs a round trip per file.
        let wanted = NSArray::from_slice(&[kMDItemFSName, kMDItemContentType, kMDItemLastUsedDate, kMDItemFSContentChangeDate].map(|name| &*name.cast::<NSString>()));
        let search = MDQueryCreate(std::ptr::null(), Retained::as_ptr(&NSString::from_str(&query)).cast(), Retained::as_ptr(&wanted).cast(), std::ptr::null());
        if search.is_null() {
            return Vec::new();
        }
        MDQuerySetMaxCount(search, GATHERED);
        let (mut plain, mut hidden) = (Vec::new(), Vec::new());
        if MDQueryExecute(search, 1) != 0 {
            for index in 0..MDQueryGetResultCount(search) {
                let name = string(search, kMDItemFSName, index).unwrap_or_default().to_lowercase();
                let later = if name.starts_with(&lower) { 0 } else if words.iter().all(|word| name.contains(&word.to_lowercase())) { 1 } else { 2 };
                // A file never opened counts from when it was last changed.
                let used = date(search, kMDItemLastUsedDate, index).or_else(|| date(search, kMDItemFSContentChangeDate, index)).unwrap_or(0.0);
                found.push((later, used, index));
            }
            found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
            // Where a file is, Spotlight only tells one file at a time: the best ones are asked about.
            for (_, _, index) in found.into_iter().take(WEIGHED) {
                let Some(path) = Retained::from_raw(MDItemCopyAttribute(MDQueryGetResultAtIndex(search, index), kMDItemPath).cast::<NSString>()) else { continue };
                let path = path.to_string();
                let name = path.rsplit_once('/').map_or(path.as_str(), |split| split.1);
                let file = Found { name: name.to_string(), folder: folder(&path), kind: string(search, kMDItemContentType, index).unwrap_or_default(), path: path.clone() };
                if !buried(&path, &home) {
                    plain.push(file);
                } else if hidden.len() < SHOWN {
                    hidden.push(file);
                }
                if plain.len() == SHOWN {
                    break;
                }
            }
        }
        CFRelease(search);
        plain.extend(hidden);
        plain.truncate(SHOWN);
        plain
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn buried() {
        let buried = |path| super::buried(path, "/Users/me");
        assert!(!buried("/Users/me/Documents/Taxes 2025.pdf"));
        assert!(!buried("/Users/me/Library")); // the folder itself, not what is in it
        assert!(!buried("/Volumes/Stick/.hidden"));
        assert!(buried("/Users/me/Library/Caches/readme.txt"));
        assert!(buried("/Users/me/code/site/node_modules/left-pad/README.md"));
        assert!(buried("/Users/me/.config/fish/config.fish"));
        assert!(buried("/Applications/Safari.app/Contents/Info.plist"));
        assert!(buried("/usr/share/man/man1/ls.1"));
    }
}
