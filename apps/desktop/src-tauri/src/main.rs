// Windows 发布构建不弹控制台。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    adk_desktop_lib::run();
}
