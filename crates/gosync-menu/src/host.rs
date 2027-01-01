// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the file manager sees: a type that provides menu entries.

use crate::ask;
use crate::emblem::{self, Emblems};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

type Ptr = *mut c_void;
type GType = usize;

/// GList
#[repr(C)]
struct List {
    data: Ptr,
    next: *mut List,
    prev: *mut List,
}

/// The beginning of ThunarxMenuProviderIface and NautilusMenuProviderInterface.
/// The first entry gives the menu for files, the second the one for the folder
/// that is open. With `window`, there is a window before the files.
#[repr(C)]
struct Interface {
    parent: [usize; 2],
    files: Ptr,
    folder: Ptr,
}

/// GInterfaceInfo
#[repr(C)]
struct InterfaceInfo {
    init: Option<unsafe extern "C" fn(*mut Interface, Ptr)>,
    finalize: Option<unsafe extern "C" fn(Ptr, Ptr)>,
    data: Ptr,
}

/// GTypeQuery
#[repr(C)]
struct Query {
    of: GType,
    name: *const c_char,
    class_size: u32,
    instance_size: u32,
}

/// The functions of the file manager and its libraries.
struct Host {
    provider: unsafe extern "C" fn() -> GType,
    /// Whether the menu functions get the window too.
    window: bool,
    location: unsafe extern "C" fn(Ptr) -> Ptr,
    item: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> Ptr,
    path: unsafe extern "C" fn(Ptr) -> *mut c_char,
    free: unsafe extern "C" fn(Ptr),
    unref: unsafe extern "C" fn(Ptr),
    append: unsafe extern "C" fn(*mut List, Ptr) -> *mut List,
    /// g_object_set, which ends with a null.
    change: unsafe extern "C" fn(Ptr, *const c_char, ...),
    connect: unsafe extern "C" fn(
        Ptr,
        *const c_char,
        unsafe extern "C" fn(Ptr, Ptr),
        Ptr,
        unsafe extern "C" fn(Ptr, Ptr),
        c_int,
    ) -> libc::c_ulong,
    object: unsafe extern "C" fn() -> GType,
    query: unsafe extern "C" fn(GType, *mut Query),
    from_name: unsafe extern "C" fn(*const c_char) -> GType,
    register: unsafe extern "C" fn(
        GType,
        *const c_char,
        u32,
        Ptr,
        u32,
        Ptr,
        u32,
    ) -> GType,
    implement: unsafe extern "C" fn(GType, GType, *const InterfaceInfo),
}

/// What the desktop has noted about files, from GIO.
struct Notes {
    file: unsafe extern "C" fn(*const c_char) -> Ptr,
    query:
        unsafe extern "C" fn(Ptr, *const c_char, c_int, Ptr, *mut Ptr) -> Ptr,
    list: unsafe extern "C" fn(Ptr, *const c_char) -> *const *const c_char,
    set: unsafe extern "C" fn(
        Ptr,
        *const c_char,
        c_int,
        *const c_void,
        c_int,
        Ptr,
        *mut Ptr,
    ) -> c_int,
    unref: unsafe extern "C" fn(Ptr),
}

/// The emblems of a file. The first one is drawn at the lower right.
const EMBLEMS: &CStr = c"metadata::emblems";
/// On the synced folder: there may be emblems of ours in it.
const OURS: &CStr = c"metadata::gosync-emblems";
const PREFIX: &str = "emblem-gosync-";

/// GFileAttributeType
const INVALID: c_int = 0;
const STRINGV: c_int = 9;
/// Of links, not of what they lead to.
const NOFOLLOW: c_int = 1;

impl Notes {
    fn new() -> Option<Notes> {
        // SAFETY: the types are those in the header files of GIO.
        unsafe {
            Some(Notes {
                file: find("g_file_new_for_path")?,
                query: find("g_file_query_info")?,
                list: find("g_file_info_get_attribute_stringv")?,
                set: find("g_file_set_attribute")?,
                unref: find("g_object_unref")?,
            })
        }
    }

    /// Does something with a file object.
    fn with<T>(&self, path: &Path, work: impl FnOnce(Ptr) -> T) -> Option<T> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: the object lives until it is given back.
        unsafe {
            let file = (self.file)(path.as_ptr());
            let done = work(file);
            (self.unref)(file);
            Some(done)
        }
    }

    /// None if the file is not there.
    fn read(&self, path: &Path, what: &CStr) -> Option<Vec<CString>> {
        // SAFETY: the texts are copied before their owner goes. Without a place
        // for an error, GIO makes none.
        let read = |file| unsafe {
            let info = (self.query)(
                file,
                what.as_ptr(),
                NOFOLLOW,
                null_mut(),
                null_mut(),
            );
            if info.is_null() {
                return None;
            }
            let (mut out, mut at) = (vec![], (self.list)(info, what.as_ptr()));
            while !at.is_null() && !(*at).is_null() {
                out.push(CStr::from_ptr(*at).to_owned());
                at = at.add(1)
            }
            (self.unref)(info);
            Some(out)
        };
        self.with(path, read)?
    }

    fn write(&self, path: &Path, what: &CStr, all: &[CString]) -> bool {
        let mut list: Vec<_> = all.iter().map(|t| t.as_ptr()).collect();
        list.push(null());
        let (kind, value) = if all.is_empty() {
            (INVALID, null())
        } else {
            (STRINGV, list.as_ptr().cast())
        };
        // SAFETY: GIO copies the list.
        let write = |file| unsafe {
            let none = null_mut();
            let what = what.as_ptr();
            (self.set)(file, what, kind, value, NOFOLLOW, none, null_mut())
        };
        self.with(path, write).is_some_and(|ok| ok != 0)
    }
}

/// With ours in front, and those of the user behind it.
fn merge(old: &[CString], emblem: &str) -> Vec<CString> {
    let name = CString::new(format!("{PREFIX}{emblem}")).ok();
    let ours = name.filter(|_| !emblem.is_empty());
    let users = old
        .iter()
        .filter(|e| !e.to_bytes().starts_with(PREFIX.as_bytes()));
    ours.into_iter().chain(users.cloned()).collect()
}

impl Emblems for Notes {
    fn set(&self, path: &Path, emblem: &str) -> bool {
        let Some(old) = self.read(path, EMBLEMS) else {
            return false;
        };
        let new = merge(&old, emblem);
        new != old && self.write(path, EMBLEMS, &new)
    }

    fn begin(&self, root: &Path) {
        if self.read(root, OURS).is_some_and(|o| o.is_empty()) {
            self.write(root, OURS, &[c"1".into()]);
        }
    }

    fn end(&self, root: &Path) -> bool {
        let ours = self.read(root, OURS).is_some_and(|o| !o.is_empty());
        if ours {
            self.write(root, OURS, &[]);
        }
        ours
    }
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();
static TYPE: AtomicUsize = AtomicUsize::new(0);

/// A function that is already in this program.
///
/// # Safety
/// `F` has to be the type of the function with this name.
unsafe fn find<F: Copy>(name: &str) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<Ptr>()) };
    let name = CString::new(name).ok()?;
    let at = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
    (!at.is_null()).then(|| std::mem::transmute_copy(&at))
}

impl Host {
    /// `who` is `thunarx` or `nautilus`.
    fn new(who: &str) -> Option<Host> {
        // SAFETY: the types are those in the header files of GLib, Thunar and
        // Nautilus.
        unsafe {
            // Since version 43, Nautilus uses GTK 4 and gives no window.
            let gtk: Option<unsafe extern "C" fn() -> u32> =
                find("gtk_get_major_version");
            Some(Host {
                provider: find(&format!("{who}_menu_provider_get_type"))?,
                window: gtk?() < 4,
                location: find(&format!("{who}_file_info_get_location"))?,
                item: find(&format!("{who}_menu_item_new"))?,
                path: find("g_file_get_path")?,
                free: find("g_free")?,
                unref: find("g_object_unref")?,
                append: find("g_list_append")?,
                change: find("g_object_set")?,
                connect: find("g_signal_connect_data")?,
                object: find("g_object_get_type")?,
                query: find("g_type_query")?,
                from_name: find("g_type_from_name")?,
                register: find("g_type_register_static_simple")?,
                implement: find("g_type_add_interface_static")?,
            })
        }
    }

    /// Makes our type known.
    ///
    /// # Safety
    /// Only while the file manager loads this library.
    unsafe fn register(&self) {
        let name = c"GoSyncMenu";
        let known = (self.from_name)(name.as_ptr());
        if known != 0 {
            return TYPE.store(known, Relaxed);
        }
        let mut q = Query {
            of: 0,
            name: null(),
            class_size: 0,
            instance_size: 0,
        };
        let object = (self.object)();
        (self.query)(object, &mut q);
        // The same as its parent, with nothing of its own.
        let ours = (self.register)(
            object,
            name.as_ptr(),
            q.class_size,
            null_mut(),
            q.instance_size,
            null_mut(),
            0,
        );
        if ours == 0 {
            return;
        }
        let info = InterfaceInfo {
            init: Some(fill),
            finalize: None,
            data: null_mut(),
        };
        (self.implement)(ours, (self.provider)(), &info);
        TYPE.store(ours, Relaxed)
    }

    /// The entries for these files. Empty if one of them has no path.
    ///
    /// # Safety
    /// `files` are file objects of the file manager.
    unsafe fn menu(&self, files: &[Ptr]) -> *mut List {
        let mut paths = vec![];
        for f in files {
            let Some(p) = self.path_of(*f) else {
                return null_mut();
            };
            paths.push(p)
        }
        if paths.is_empty() {
            return null_mut();
        }
        let Some((at, all)) = ask::offer(&ask::sockets(), &paths) else {
            return null_mut();
        };
        let mut list = null_mut();
        for e in all {
            let name = CString::new(format!("GoSync::{}", e.how));
            let (Ok(name), Ok(text)) = (name, CString::new(e.text)) else {
                continue;
            };
            let empty = c"".as_ptr();
            let item = (self.item)(name.as_ptr(), text.as_ptr(), empty, null());
            if item.is_null() {
                continue;
            }
            if e.off {
                // Thunar and Nautilus have the same name for it.
                let (name, no): (_, c_int) = (c"sensitive".as_ptr(), 0);
                (self.change)(item, name, no, null::<c_char>());
            }
            let what = Box::new(Chosen {
                at: at.clone(),
                how: e.how,
                paths: paths.clone(),
            });
            (self.connect)(
                item,
                c"activate".as_ptr(),
                activate,
                Box::into_raw(what).cast(),
                forget,
                0,
            );
            list = (self.append)(list, item)
        }
        list
    }

    /// # Safety
    /// `file` is a file object of the file manager.
    unsafe fn path_of(&self, file: Ptr) -> Option<String> {
        let place = (self.location)(file);
        if place.is_null() {
            return None;
        }
        let text = (self.path)(place);
        (self.unref)(place);
        if text.is_null() {
            return None;
        }
        let path = CStr::from_ptr(text).to_str().ok().map(String::from);
        (self.free)(text.cast());
        path
    }
}

/// What an entry of the menu does.
struct Chosen {
    /// The socket for the drive that offered it.
    at: PathBuf,
    how: String,
    paths: Vec<String>,
}

/// Opens the window, or brings the one to the front that is there.
fn show_window() {
    use std::process::{Command, Stdio};
    let mut c = Command::new("gosync");
    c.stdin(Stdio::null()).stdout(Stdio::null());
    if let Ok(mut child) = c.stderr(Stdio::null()).spawn() {
        // Somebody has to wait for it, or its number stays taken.
        std::thread::spawn(move || child.wait());
    }
}

unsafe extern "C" fn activate(_: Ptr, what: Ptr) {
    let what = &*(what as *const Chosen);
    let _ = catch_unwind(|| {
        let heard = ask::chosen(&what.at, &what.how, &what.paths);
        // The question is in the window of GoSync.
        if heard && what.how.starts_with("ask-") {
            show_window()
        }
    });
}

/// The entry is gone.
unsafe extern "C" fn forget(what: Ptr, _: Ptr) {
    drop(Box::from_raw(what as *mut Chosen))
}

unsafe extern "C" fn fill(i: *mut Interface, _: Ptr) {
    let host = HOST.get().and_then(Option::as_ref);
    if host.is_some_and(|h| h.window) {
        (*i).files = with_window as *mut c_void
    } else {
        (*i).files = without_window as *mut c_void
    }
}

unsafe extern "C" fn with_window(_: Ptr, _: Ptr, l: *mut List) -> *mut List {
    menu_for(l)
}

unsafe extern "C" fn without_window(_: Ptr, l: *mut List) -> *mut List {
    menu_for(l)
}

/// A mistake in here must not take the file manager down with it.
unsafe fn menu_for(mut l: *mut List) -> *mut List {
    let work = || {
        let host = HOST.get()?.as_ref()?;
        let mut files = vec![];
        while !l.is_null() {
            files.push((*l).data);
            l = (*l).next
        }
        Some(host.menu(&files))
    };
    let made = catch_unwind(AssertUnwindSafe(work));
    made.ok().flatten().unwrap_or(null_mut())
}

unsafe fn begin(who: &str) {
    let _ = catch_unwind(|| {
        if TYPE.load(Relaxed) != 0 {
            return;
        }
        let Some(h) = HOST.get_or_init(|| Host::new(who)) else {
            return;
        };
        h.register();
        for at in ask::sockets() {
            std::thread::spawn(move || {
                if let Some(n) = Notes::new() {
                    emblem::follow(&at, &n)
                }
            });
        }
    });
}

unsafe fn types(list: *mut *const GType, n: *mut c_int) {
    *list = TYPE.as_ptr();
    *n = (TYPE.load(Relaxed) != 0).into()
}

/// Called by Thunar.
///
/// # Safety
/// Only for Thunar.
#[no_mangle]
pub unsafe extern "C" fn thunar_extension_initialize(_: Ptr) {
    begin("thunarx")
}

/// # Safety
/// Only for Thunar.
#[no_mangle]
pub unsafe extern "C" fn thunar_extension_shutdown() {}

/// # Safety
/// Only for Thunar.
#[no_mangle]
pub unsafe extern "C" fn thunar_extension_list_types(
    list: *mut *const GType,
    n: *mut c_int,
) {
    types(list, n)
}

/// Called by Nautilus.
///
/// # Safety
/// Only for Nautilus.
#[no_mangle]
pub unsafe extern "C" fn nautilus_module_initialize(_: Ptr) {
    begin("nautilus")
}

/// # Safety
/// Only for Nautilus.
#[no_mangle]
pub unsafe extern "C" fn nautilus_module_shutdown() {}

/// # Safety
/// Only for Nautilus.
#[no_mangle]
pub unsafe extern "C" fn nautilus_module_list_types(
    list: *mut *const GType,
    n: *mut c_int,
) {
    types(list, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_emblems_of_the_user() {
        let list = |all: &[&str]| -> Vec<CString> {
            all.iter().map(|t| CString::new(*t).unwrap()).collect()
        };
        let mine = list(&["emblem-favorite", "emblem-gosync-cloud"]);
        assert_eq!(merge(&mine, ""), list(&["emblem-favorite"]));
        let tick = ["emblem-gosync-keep", "emblem-favorite"];
        assert_eq!(merge(&mine, "keep"), list(&tick));
        assert_eq!(merge(&[], "cloud"), list(&["emblem-gosync-cloud"]));
        assert!(merge(&[], "").is_empty());
    }
}
