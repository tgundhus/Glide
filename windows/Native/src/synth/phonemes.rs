//! eSpeak has one process-wide voice. Only the isolated reply worker owns it.
use regex::Regex;
use std::{
    ffi::{CStr, CString, c_char},
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{LazyLock, Mutex, MutexGuard},
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

type Initialize = unsafe extern "C" fn(i32, i32, *const c_char, i32) -> i32;
type SetVoice = unsafe extern "C" fn(*const c_char) -> i32;
type ReadClause = unsafe extern "C" fn(*mut *const c_char, i32, i32, *mut i32) -> *const c_char;
type Terminate = unsafe extern "C" fn() -> i32;
type Symbol = unsafe extern "system" fn() -> isize;

struct Library(HMODULE);

impl Library {
    fn symbol(&self, name: &CStr) -> Result<Symbol, ()> {
        // SAFETY: The module is live and the symbol name is terminated.
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }.ok_or(())
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: This is the only owner. Initialized engines terminate before release.
        unsafe { FreeLibrary(self.0) };
    }
}

pub(super) struct Phonemes {
    set_voice: SetVoice,
    read: ReadClause,
    terminate: Terminate,
    _library: Library,
    _exclusive: MutexGuard<'static, ()>,
}

impl Phonemes {
    // The worker already holds the verified voice pack leases. Keep eSpeak's data
    // path relative so an account name outside the Windows code page still works.
    pub(super) fn new(directory: &Path) -> Result<Self, ()> {
        static ACTIVE: Mutex<()> = Mutex::new(());
        let exclusive = ACTIVE.try_lock().map_err(|_| ())?;
        if !directory.is_absolute()
            || directory != std::env::current_dir().map_err(|_| ())?
            || !directory.join("espeak-ng-data").is_dir()
        {
            return Err(());
        }
        let path = directory.join("espeak-ng.dll");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: Absolute, NUL-terminated path into the locked pack. Only Windows
        // system libraries are searched for additional dependencies.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(());
        }
        let library = Library(module);
        // SAFETY: These signatures match the pinned eSpeak NG C ABI. All pointers
        // remain scoped to this module, including on failed initialization.
        unsafe {
            use std::mem::transmute;
            let initialize = transmute::<Symbol, Initialize>(library.symbol(c"espeak_Initialize")?);
            let set_voice =
                transmute::<Symbol, SetVoice>(library.symbol(c"espeak_SetVoiceByName")?);
            let read = transmute::<Symbol, ReadClause>(
                library.symbol(c"espeak_TextToPhonemesWithTerminator")?,
            );
            let terminate = transmute::<Symbol, Terminate>(library.symbol(c"espeak_Terminate")?);
            const SYNCHRONOUS: i32 = 2;
            const DO_NOT_EXIT: i32 = 0x8000;
            if initialize(SYNCHRONOUS, 0, c".".as_ptr(), DO_NOT_EXIT) <= 0 {
                return Err(());
            }
            Ok(Self {
                set_voice,
                read,
                terminate,
                _library: library,
                _exclusive: exclusive,
            })
        }
    }

    pub(super) fn convert(&mut self, no: bool, text: &str) -> Result<String, ()> {
        if !plain_text(text) {
            return Err(());
        }
        let voice = if no { c"nb" } else { c"en-gb-x-rp" };
        // SAFETY: The worker owns the initialized engine and both names are static C strings.
        if unsafe { (self.set_voice)(voice.as_ptr()) } != 0 {
            return Err(());
        }
        let input = CString::new(text).map_err(|_| ())?;
        let result = self.clauses(&input);
        let mut bytes = input.into_bytes_with_nul();
        bytes.fill(0);
        std::hint::black_box(&bytes);
        result
    }

    fn clauses(&self, input: &CStr) -> Result<String, ()> {
        const UTF8: i32 = 1;
        const IPA: i32 = 2;
        let mut cursor = input.as_ptr();
        let end = cursor.wrapping_add(input.count_bytes());
        let mut result = String::new();
        while !cursor.is_null() {
            let start = cursor;
            let mut terminator = 0;
            // SAFETY: Input is a live NUL-terminated buffer. Only the cursor and
            // terminator are writable. No SSML or inline phoneme flags are enabled.
            let output = unsafe { (self.read)(&mut cursor, UTF8, IPA, &mut terminator) };
            if output.is_null() || (!cursor.is_null() && (cursor <= start || cursor > end)) {
                return Err(());
            }
            // SAFETY: Each successful call returns a terminated engine-owned string,
            // consumed before the next call can overwrite it.
            let clause = unsafe { CStr::from_ptr(output) }.to_str().map_err(|_| ())?;
            append(&mut result, clause, terminator);
        }
        Ok(result)
    }
}

impl Drop for Phonemes {
    fn drop(&mut self) {
        // SAFETY: One successful initialization, with the module and lock still held.
        unsafe { (self.terminate)() };
    }
}

fn plain_text(text: &str) -> bool {
    static UNSAFE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}<>]|\[\[|\]\]").unwrap());
    !text.is_empty()
        && text.len() <= 960
        && text.encode_utf16().count() <= 240
        && !UNSAFE.is_match(text)
}

fn append(result: &mut String, clause: &str, terminator: i32) {
    static FLAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^)]*\)").unwrap());
    let cleaned = FLAG.replace_all(clause, "");
    let clause = cleaned.trim();
    if clause.is_empty() {
        return;
    }
    if !result.is_empty() {
        result.push(' ');
    }
    result.push_str(clause);
    // eSpeak encodes clause kind, intonation and pause length in the low 20 bits.
    result.push_str(match terminator & 0xfffff {
        0x80028 => ".",
        0x82028 => "?",
        0x8302d => "!",
        0x41014 => ",",
        0x4001e => ":",
        0x4101e => ";",
        _ => "",
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_bounded_plain_text() {
        for text in [
            "",
            "<speak>Hello</speak>",
            "[[h@loU]]",
            "Hello\0world",
            "\u{1}+20pTest",
            "Hidden\u{202e}command",
            "hello]]",
            "[[hello",
            &"a".repeat(241),
            &"😀".repeat(121),
        ] {
            assert!(!plain_text(text));
        }
        assert!(plain_text("Åpne nå, Åse. Er du klar?"));
        assert!(plain_text(&"Å".repeat(240)));
        assert!(plain_text(&"😀".repeat(120)));
        assert!(Phonemes::new(Path::new(".")).is_err());
    }

    #[test]
    fn retains_clause_boundaries_and_discards_language_flags() {
        let mut en = String::new();
        for (text, terminator) in [
            ("(en)fˈɜːst", 0x4001e),
            ("stˈɑːt", 0x4101e),
            (" nˈɛkst ", 0x41014),
            ("stˈɒp", 0x80028),
            ("dˈʌn", 0x82028),
            ("jˈɛs", 0x8302d),
        ] {
            append(&mut en, text, terminator | 0x100000);
        }
        assert_eq!(en, "fˈɜːst: stˈɑːt; nˈɛkst, stˈɒp. dˈʌn? jˈɛs!");
        let mut no = String::new();
        append(&mut no, "(nb) ˈɔpna nˈoː ", 0x41014);
        append(&mut no, "(en)", 0x4001e);
        append(&mut no, "ˈoːsa", 0x80028);
        append(&mut no, "ˌɛːr dʉː klˈar?", 0);
        assert_eq!(no, "ˈɔpna nˈoː, ˈoːsa. ˌɛːr dʉː klˈar?");
    }
}
