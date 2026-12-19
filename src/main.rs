#![windows_subsystem = "windows"]

use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use regex::Regex;
use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, TranslateMessage, MSG,
};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const ROBLOX_APP_ID: &str = "1071175301402480722";
const VMWARE_APP_ID: &str = "1583736831537586249";
const VMRUN_PATH: &str = r"C:\Program Files\VMware\VMware Workstation\vmrun.exe";

const PORTFOLIO_URL: &str = "https://guesttox.github.io";
const ROBLOX_PROFILE_URL: &str = "https://www.roblox.com/users/1192642540/profile";
const ROBLOX_ICON_URL: &str =
    "https://github.com/GuestTox/Rich-Blox-Presence/blob/main/icon.png?raw=true";

#[derive(Debug, PartialEq, Clone)]
enum ActiveContext {
    Roblox {
        place_id: String,
        place_name: String,
        game_url: String,
        launch_time: i64,
    },
    Vmware {
        vm_name: String,
        distro_label: String,
        vm_count: usize,
    },
    Idle,
}

impl ActiveContext {
    fn app_id(&self) -> Option<&'static str> {
        match self {
            ActiveContext::Roblox { .. } => Some(ROBLOX_APP_ID),
            ActiveContext::Vmware { .. } => Some(VMWARE_APP_ID),
            ActiveContext::Idle => None,
        }
    }
}

fn main() {
    thread::spawn(|| {
        rpc_worker_loop();
    });

    let tray_menu = Menu::new();
    let portfolio_item = MenuItem::new("GuestTox's Website", true, None);
    let exit_item = MenuItem::new("Exit", true, None);

    let _ = tray_menu.append(&portfolio_item);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&exit_item);

    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("SongodaRPC")
        .with_icon(create_default_icon())
        .build()
        .expect("Failed to create tray icon");

    let portfolio_id = portfolio_item.id().clone();
    let exit_id = exit_item.id().clone();

    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if event.id == portfolio_id {
            open_url(PORTFOLIO_URL);
        } else if event.id == exit_id {
            std::process::exit(0);
        }
    })));

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn open_url(url: &str) {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", url]);

    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x08000000);

    let _ = cmd.spawn();
}

fn create_default_icon() -> Icon {
    let size = 32u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let in_border = x < 3 || x >= size - 3 || y < 3 || y >= size - 3;
            if in_border {
                rgba.extend_from_slice(&[88, 101, 242, 255]);
            } else {
                rgba.extend_from_slice(&[30, 31, 34, 255]);
            }
        }
    }
    Icon::from_rgba(rgba, size, size).expect("Failed to build icon")
}

fn rpc_worker_loop() {
    let mut sys = System::new();
    let http_client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let place_id_re = Regex::new(r"placeId%3D(\d+)").unwrap();
    let launch_time_re = Regex::new(r"launchtime:(\d+)").unwrap();
    let title_re = Regex::new(r#"<h1 class="game-name" title="([^"]+)""#).unwrap();

    let mut client: Option<DiscordIpcClient> = None;
    let mut current_context = ActiveContext::Idle;
    let mut vmware_session_start: i64 = 0;

    // Cache the last scraped Roblox game so we don't spam HTTP requests every 5s
    let mut cached_cmdline = String::new();
    let mut cached_roblox_info: Option<(String, String, String, i64)> = None;

    loop {
        let next_context = detect_context(
            &mut sys,
            &http_client,
            &place_id_re,
            &launch_time_re,
            &title_re,
            &mut cached_cmdline,
            &mut cached_roblox_info,
        );

        if next_context != current_context {
            let switching_app = next_context.app_id() != current_context.app_id();

            if switching_app {
                if let Some(mut c) = client.take() {
                    let _ = c.close();
                }

                if let Some(new_id) = next_context.app_id() {
                    if let Ok(mut new_client) = DiscordIpcClient::new(new_id) {
                        if new_client.connect().is_ok() {
                            vmware_session_start = now_unix();
                            client = Some(new_client);
                        }
                    }
                }
            }

            if let Some(ref mut c) = client {
                update_presence(c, &next_context, vmware_session_start);
            }

            current_context = next_context;
        } else if client.is_none() && current_context != ActiveContext::Idle {
            if let Some(id) = current_context.app_id() {
                if let Ok(mut new_client) = DiscordIpcClient::new(id) {
                    if new_client.connect().is_ok() {
                        update_presence(&mut new_client, &current_context, vmware_session_start);
                        client = Some(new_client);
                    }
                }
            }
        }

        thread::sleep(Duration::from_secs(5));
    }
}

fn detect_context(
    sys: &mut System,
    http_client: &reqwest::blocking::Client,
    place_id_re: &Regex,
    launch_time_re: &Regex,
    title_re: &Regex,
    cached_cmdline: &mut String,
    cached_roblox_info: &mut Option<(String, String, String, i64)>,
) -> ActiveContext {
    // Only refresh process names & command lines (minimal CPU/RAM overhead)
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );

    let roblox_proc = sys
        .processes()
        .values()
        .find(|p| p.name().to_string_lossy().eq_ignore_ascii_case("RobloxPlayerBeta.exe"));

    if let Some(proc) = roblox_proc {
        let cmd_arg = proc
            .cmd()
            .get(1)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();

        if !cmd_arg.is_empty() && cmd_arg != *cached_cmdline {
            *cached_cmdline = cmd_arg.clone();

            if let Some(caps) = place_id_re.captures(&cmd_arg) {
                let place_id = caps[1].to_string();
                let game_url = format!("https://www.roblox.com/games/{}/", place_id);

                let launch_time = launch_time_re
                    .captures(&cmd_arg)
                    .and_then(|c| c[1].parse::<i64>().ok())
                    .map(|ms| ms / 1000)
                    .unwrap_or_else(now_unix);

                let place_name = fetch_roblox_place_name(http_client, &game_url, title_re)
                    .unwrap_or_else(|| "a Roblox Experience".to_string());

                *cached_roblox_info = Some((place_id, place_name, game_url, launch_time));
            }
        }

        if let Some((place_id, place_name, game_url, launch_time)) = cached_roblox_info.clone() {
            return ActiveContext::Roblox {
                place_id,
                place_name,
                game_url,
                launch_time,
            };
        }
    } else {
        // Clear Roblox cache when process closes
        cached_cmdline.clear();
        *cached_roblox_info = None;
    }

    // Check VMware running VMs
    if let Some((vm_name, guest_os, vm_count)) = get_active_vmware_vm() {
        let distro_label = map_guest_os(&guest_os);
        return ActiveContext::Vmware {
            vm_name,
            distro_label: distro_label.to_string(),
            vm_count,
        };
    }

    ActiveContext::Idle
}

fn fetch_roblox_place_name(
    http_client: &reqwest::blocking::Client,
    game_url: &str,
    title_re: &Regex,
) -> Option<String> {
    let html = http_client.get(game_url).send().ok()?.text().ok()?;
    let caps = title_re.captures(&html)?;
    Some(caps[1].to_string())
}

fn get_active_vmware_vm() -> Option<(String, String, usize)> {
    let mut cmd = Command::new(VMRUN_PATH);
    cmd.arg("list");

    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x08000000);

    let output = cmd.output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    let vmx_paths: Vec<&str> = stdout
        .lines()
        .skip(1)
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();

    let vm_count = vmx_paths.len();
    let first_vmx = *vmx_paths.first()?;

    let vmx_content = fs::read_to_string(first_vmx).ok()?;
    let mut display_name = String::from("Virtual Machine");
    let mut guest_os = String::from("other");

    for line in vmx_content.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "displayName" => display_name = val.to_string(),
                "guestOS" => guest_os = val.to_string(),
                _ => {}
            }
        }
    }

    Some((display_name, guest_os, vm_count))
}

fn map_guest_os(guest_os: &str) -> &'static str {
    let os = guest_os.to_lowercase();
    if os.contains("debian") {
"Debian GNU/Linux"
} else if os.contains("ubuntu") {
"Ubuntu Linux"
} else if os.contains("windows11") {
"Windows 11"
} else if os.contains("windows10") {
"Windows 10"
} else if os.contains("other6xlinux") || os.contains("other5xlinux") {
"Custom Linux Kernel"
} else {
"Virtualized OS"
}
}
fn update_presence(client: &mut DiscordIpcClient, ctx: &ActiveContext, vmware_start_ts: i64) {
match ctx {
ActiveContext::Roblox {
place_name,
game_url,
launch_time,
..
} => {
let state_text = format!("Currently in {}", place_name);
let payload = activity::Activity::new()
.details("Playing Roblox")
.state(&state_text)
.timestamps(activity::Timestamps::new().start(*launch_time))
.assets(
activity::Assets::new()
.large_image(ROBLOX_ICON_URL)
.large_text("Roblox SDK by GuestTox"),
)
.buttons(vec![
activity::Button::new("See game page", game_url),
activity::Button::new("Go to profile", ROBLOX_PROFILE_URL),
]);
if client.set_activity(payload).is_err() {
let _ = client.close();
}
}
ActiveContext::Vmware {
vm_name,
distro_label,
vm_count,
} => {
let details_text = format!("Running: {}", vm_name);
let state_text = format!("OS: {}", distro_label);
let large_text = if *vm_count == 1 {
"Running 1 VM".to_string()
} else {
format!("Running {} VMs", vm_count)
};
let payload = activity::Activity::new()
.details(&details_text)
.state(&state_text)
.assets(
activity::Assets::new()
.large_image("icon")
.large_text(&large_text),
)
.timestamps(activity::Timestamps::new().start(vmware_start_ts));
if client.set_activity(payload).is_err() {
let _ = client.close();
}
}
ActiveContext::Idle => {}
}
}
fn now_unix() -> i64 {
SystemTime::now()
.duration_since(UNIX_EPOCH)
.unwrap_or_default()
.as_secs() as i64
}
