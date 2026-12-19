#[path = "support/display.rs"]
mod display;

use display::show;
use std::time::Instant;
use xcap::{Monitor, XCapResult};

fn main() -> XCapResult<()> {
    let start = Instant::now();
    let monitors = Monitor::all()?;
    println!("Monitor::all() 运行耗时: {:?}", start.elapsed());

    for monitor in monitors {
        println!(
            "Monitor:\n id: {}\n name: {}\n friendly_name: {}\n position: ({}, {})\n size: ({}, {})\n rotation: {}\n scale: {}\n frequency: {}\n primary: {}\n builtin: {}\n",
            show(monitor.id()),
            show(monitor.name()),
            show(monitor.friendly_name()),
            show(monitor.x()),
            show(monitor.y()),
            show(monitor.width()),
            show(monitor.height()),
            show(monitor.rotation()),
            show(monitor.scale_factor()),
            show(monitor.frequency()),
            show(monitor.is_primary()),
            show(monitor.is_builtin()),
        );
    }

    let monitor = Monitor::from_point(100, 100).and_then(|m| m.friendly_name());
    println!("Monitor::from_point(100, 100): {}", show(monitor));
    println!("运行耗时: {:?}", start.elapsed());
    Ok(())
}
