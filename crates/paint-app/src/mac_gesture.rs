//! macOS trackpad gestures that winit's egui backend does not forward.
//!
//! egui-winit 0.29 ignores `WindowEvent::RotationGesture`, so the rotate gesture never
//! reaches `InputState`. A local NSEvent monitor keeps the angle until the next frame.

#[cfg(target_os = "macos")]
mod imp {
    use std::ptr::NonNull;
    use std::sync::{Mutex, Once};

    use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};

    static ROTATION_RADIANS: Mutex<f32> = Mutex::new(0.0);
    static INSTALL: Once = Once::new();

    /// Take the rotation accumulated since the previous frame, in radians.
    pub fn take_rotation_radians() -> f32 {
        match ROTATION_RADIANS.lock() {
            Ok(mut v) => {
                let out = *v;
                *v = 0.0;
                out
            }
            Err(_) => 0.0,
        }
    }

    pub fn install() {
        INSTALL.call_once(|| unsafe {
            let handler = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
                let raw = event;
                let event = event.as_ref();
                if event.r#type() == NSEventType::Rotate {
                    // AppKit reports counter-clockwise as positive; our view angle is clockwise
                    // positive, so flip it here.
                    let radians = -(event.rotation() as f32).to_radians();
                    if radians.is_finite() {
                        if let Ok(mut total) = ROTATION_RADIANS.lock() {
                            *total += radians;
                        }
                    }
                }
                raw.as_ptr()
            });
            if let Some(monitor) =
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::Rotate, &handler)
            {
                // The monitor is process-wide for the lifetime of the app; keep it installed.
                std::mem::forget(monitor);
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn take_rotation_radians() -> f32 {
        0.0
    }

    pub fn install() {}
}

pub use imp::{install, take_rotation_radians};
