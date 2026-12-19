use serde_json::{json, Value};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

#[cfg(target_os = "android")]
pub struct OrientationPlugin(pub tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
pub struct GalleryExport(pub tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_orientation(landscape: bool, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setOrientation", serde_json::json!({"landscape": landscape})).await
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "ios")]
static IOS_STATUS_BAR_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "ios")]
static IOS_STATUS_BAR_HOOK: std::sync::Once = std::sync::Once::new();

#[cfg(target_os = "ios")]
extern "C" fn ios_prefers_status_bar_hidden(
    _this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
) -> objc2::runtime::Bool {
    objc2::runtime::Bool::new(IOS_STATUS_BAR_HIDDEN.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(target_os = "ios")]
extern "C" fn ios_prefers_home_indicator_auto_hidden(
    _this: *mut objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
) -> objc2::runtime::Bool {
    objc2::runtime::Bool::new(IOS_STATUS_BAR_HIDDEN.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn set_orientation(app: tauri::AppHandle, landscape: bool) -> Result<(), String> {
    IOS_STATUS_BAR_HIDDEN.store(landscape, std::sync::atomic::Ordering::Relaxed);
    app.run_on_main_thread(move || {
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
        use objc2::{msg_send, sel};
        use std::ffi::{c_char, c_void};

        extern "C" {
            fn object_getClass(obj: *const AnyObject) -> *mut AnyClass;
            fn class_replaceMethod(
                cls: *mut AnyClass,
                name: Sel,
                imp: unsafe extern "C" fn(),
                types: *const c_char,
            ) -> Option<unsafe extern "C" fn()>;
        }

        // SAFETY: Runs on the main thread; all ObjC classes and selectors are standard UIKit APIs (iOS 16+).
        unsafe {
            let Some(app_cls) = AnyClass::get(c"UIApplication") else { return };
            let Some(scene_cls) = AnyClass::get(c"UIWindowScene") else { return };
            let Some(prefs_cls) = AnyClass::get(c"UIWindowSceneGeometryPreferencesIOS") else { return };

            let shared_app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if shared_app.is_null() {
                return;
            }
            let scenes: *mut AnyObject = msg_send![shared_app, connectedScenes];
            if scenes.is_null() {
                return;
            }
            let all_scenes: *mut AnyObject = msg_send![scenes, allObjects];
            if all_scenes.is_null() {
                return;
            }
            let count: usize = msg_send![all_scenes, count];

            // UIInterfaceOrientationMaskPortrait = 1 << 1 (2)
            // UIInterfaceOrientationMaskLandscape = (1 << 3) | (1 << 4) (24)
            let mask: usize = if landscape {
                (1usize << 3) | (1usize << 4)
            } else {
                1usize << 1
            };

            for i in 0..count {
                let scene: *mut AnyObject = msg_send![all_scenes, objectAtIndex: i];
                if scene.is_null() {
                    continue;
                }
                let is_window_scene: Bool = msg_send![scene, isKindOfClass: scene_cls];
                if !is_window_scene.as_bool() {
                    continue;
                }
                let alloc: *mut AnyObject = msg_send![prefs_cls, alloc];
                if !alloc.is_null() {
                    let prefs: *mut AnyObject = msg_send![alloc, initWithInterfaceOrientations: mask];
                    if let Some(prefs) = Retained::from_raw(prefs) {
                        let nil_handler: *const c_void = std::ptr::null();
                        let _: () = msg_send![
                            scene,
                            requestGeometryUpdateWithPreferences: &*prefs,
                            errorHandler: nil_handler
                        ];
                    }
                }

                // Update rootViewController status bar & home indicator visibility.
                let windows: *mut AnyObject = msg_send![scene, windows];
                if windows.is_null() {
                    continue;
                }
                let win_count: usize = msg_send![windows, count];
                for w in 0..win_count {
                    let window: *mut AnyObject = msg_send![windows, objectAtIndex: w];
                    if window.is_null() {
                        continue;
                    }
                    let root_vc: *mut AnyObject = msg_send![window, rootViewController];
                    if root_vc.is_null() {
                        continue;
                    }
                    IOS_STATUS_BAR_HOOK.call_once(|| {
                        let vc_cls = object_getClass(root_vc);
                        if !vc_cls.is_null() {
                            let status_imp: unsafe extern "C" fn() = std::mem::transmute(
                                ios_prefers_status_bar_hidden as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                            );
                            let home_imp: unsafe extern "C" fn() = std::mem::transmute(
                                ios_prefers_home_indicator_auto_hidden as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                            );
                            class_replaceMethod(vc_cls, sel!(prefersStatusBarHidden), status_imp, c"B@:".as_ptr());
                            class_replaceMethod(vc_cls, sel!(prefersHomeIndicatorAutoHidden), home_imp, c"B@:".as_ptr());
                        }
                    });
                    let _: () = msg_send![root_vc, setNeedsStatusBarAppearanceUpdate];
                    let _: () = msg_send![root_vc, setNeedsUpdateOfHomeIndicatorAutoHidden];
                }
            }
        }
    })
    .map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
pub fn set_orientation(landscape: bool) -> Result<(), String> {
    let _ = landscape;
    Err("当前平台不支持原生屏幕方向切换".into())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_immersive(immersive: bool, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setImmersive", serde_json::json!({"immersive": immersive})).await
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_system_bar_color(color: String, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setSystemBarColor", serde_json::json!({"color": color})).await
        .map_err(|error| error.to_string())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub fn set_immersive(immersive: bool) -> Result<(), String> {
    let _ = immersive;
    Ok(())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub fn set_system_bar_color(color: String) -> Result<(), String> {
    let _ = color;
    Ok(())
}

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn save_download_to_gallery(
    app: tauri::AppHandle,
    id: String,
    plugin: tauri::State<'_, GalleryExport>,
) -> Result<Value, String> {
    let downloads = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("hpp")
        .join("downloads");
    let export = tauri::async_runtime::spawn_blocking(move || {
        hghub_hpp::download::prepare_gallery_export(&downloads, &id)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.message)?;
    #[derive(serde::Deserialize)]
    struct Saved {
        uri: String,
        name: String,
        mime: String,
        remuxed: bool,
    }
    let saved = plugin
        .0
        .run_mobile_plugin_async::<Saved>(
            "saveVideo",
            json!({
                "videoPath": export.video_path,
                "audioPath": export.audio_path,
                "fileName": export.title,
                "mime": export.mime,
                "direct": export.direct,
            }),
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(json!({
        "uri": saved.uri,
        "name": saved.name,
        "mime": saved.mime,
        "remuxed": saved.remuxed,
    }))
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub async fn save_download_to_gallery(id: String) -> Result<Value, String> {
    let _ = id;
    Err("仅 Android 支持保存到相册".into())
}

#[tauri::command]
pub fn app_boot() -> Value {
    json!({"strict_security":crate::network_policy::strict_security()})
}
#[tauri::command]
pub fn security_set(strict: bool) -> Result<bool, String> {
    crate::network_policy::set_strict_security(strict)?;
    Ok(crate::network_policy::strict_security())
}
#[tauri::command]
pub fn debug_log(app: tauri::AppHandle, msg: String) -> Result<(), String> {
    crate::logging::append_debug(&app.path().app_data_dir().map_err(|e| e.to_string())?, &msg)
}
#[tauri::command]
pub fn open_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let target = crate::network_policy::parse_target(&url)?;
    app.opener()
        .open_url(target.as_str(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_external_media(app: tauri::AppHandle, url: String) -> Result<(), String> {
    hghub_hpp::model::url(&url, true, true).map_err(|e| e.message)?;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}
