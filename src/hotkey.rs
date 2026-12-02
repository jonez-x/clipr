//! Systemweite Taste für einen manuellen Clip („jetzt speichern“), auch während League im Vordergrund ist.
//! Ein eigener Thread hält die Registrierung und meldet jeden Tastendruck an die Aufnahme-Schleife.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

static PRESSED: OnceLock<Mutex<Sender<SystemTime>>> = OnceLock::new();
static THREAD: AtomicU32 = AtomicU32::new(0);

/// Einmal beim Start: wohin Tastendrücke gemeldet werden.
pub fn init(sender: Sender<SystemTime>) {
    let _ = PRESSED.set(Mutex::new(sender));
}

/// Meldet die gewählte Taste an (die alte wird freigegeben). 0 schaltet sie ab.
pub fn register(choice: i32) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
        UnregisterHotKey, VK_F9, VK_F10,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
    };

    let old = THREAD.swap(0, Ordering::SeqCst);
    if old != 0 {
        unsafe {
            let _ = PostThreadMessageW(old, WM_QUIT, Default::default(), Default::default());
        }
    }
    let (mods, key): (HOT_KEY_MODIFIERS, u32) = match choice {
        1 => (MOD_ALT, VK_F10.0 as u32),
        2 => (MOD_ALT, VK_F9.0 as u32),
        3 => (MOD_CONTROL | MOD_SHIFT, 'S' as u32),
        _ => return,
    };
    std::thread::spawn(move || unsafe {
        // Ist die Taste schon von einem anderen Programm belegt, bleibt sie ohne Wirkung.
        if RegisterHotKey(None, 1, mods | MOD_NOREPEAT, key).is_err() {
            return;
        }
        THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY
                && let Some(sender) = PRESSED.get()
            {
                let _ = sender.lock().unwrap().send(SystemTime::now());
            }
        }
        let _ = UnregisterHotKey(None, 1);
    });
}
