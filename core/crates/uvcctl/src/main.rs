//! `uvcctl` for Windows and Linux: list cameras, dump controls, get/set standard and profile controls.
//! The macOS build of `uvcctl` is the Swift one in `Sources/uvcctl`.

#[cfg(any(target_os = "linux", windows))]
fn main() {
    std::process::exit(cli::run(std::env::args().skip(1).collect()));
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() {
    eprintln!("this uvcctl targets Windows and Linux; on macOS use the Swift one: swift run uvcctl");
    std::process::exit(2);
}

#[cfg(any(target_os = "linux", windows))]
mod cli {
    use camdeck_core::backend::{DeviceInfo, Platform, Query};
    use camdeck_core::control::StandardControl;
    use camdeck_core::device::Device;
    use camdeck_platform::Native;
    use std::{thread, time::Duration};

    const USAGE: &str = "usage: uvcctl [--camera <name|vid:pid>] <list | report | get <control> | set <control> <value...>>";

    type Dev = Device<<Native as Platform>::Backend>;

    pub fn run(mut args: Vec<String>) -> i32 {
        let mut filter = None;
        if args.first().is_some_and(|a| a == "--camera") && args.len() >= 2 {
            filter = Some(args.remove(1));
            args.remove(0);
        }
        let platform = Native::default();
        let infos = match platform.enumerate() {
            Ok(v) => v,
            Err(e) => return fail(&format!("enumerate: {e}")),
        };
        let infos: Vec<_> = infos.into_iter().filter(|d| filter.as_deref().is_none_or(|f| matches(d, f))).collect();
        match args.first().map(String::as_str) {
            Some("list") | None => {
                if infos.is_empty() {
                    println!("no UVC cameras found");
                }
                for d in &infos {
                    let xus: Vec<_> = d.topology.extension_units.iter().map(|u| format!("{}={}", u.id, u.guid)).collect();
                    println!("{:04x}:{:04x}  {}  {}  [{}]", d.vendor_id, d.product_id, d.name, d.path, xus.join(", "));
                }
                0
            }
            Some("report") => {
                let Some(dev) = open_first(&platform, &infos, |_| true) else { return fail("no camera found") };
                report(&dev);
                0
            }
            Some("get") if args.len() == 2 => get(&platform, &infos, &args[1]),
            Some("set") if args.len() >= 3 => set(&platform, &infos, &args[1], &args[2..]),
            _ => fail(USAGE),
        }
    }

    fn matches(d: &DeviceInfo, f: &str) -> bool {
        let id = format!("{:04x}:{:04x}", d.vendor_id, d.product_id);
        id.eq_ignore_ascii_case(f) || d.name.to_lowercase().contains(&f.to_lowercase()) || d.path == f
    }

    fn open_first(platform: &Native, infos: &[DeviceInfo], want: impl Fn(&Dev) -> bool) -> Option<Dev> {
        infos.iter().find_map(|i| {
            let backend = platform.open(i).map_err(|e| eprintln!("{}: {e}", i.name)).ok()?;
            let dev = Device::new(i.clone(), backend);
            want(&dev).then_some(dev)
        })
    }

    fn report(dev: &Dev) {
        let i = dev.info();
        println!("{} ({:04x}:{:04x}) profile: {}", i.name, i.vendor_id, i.product_id, dev.profile().name);
        for s in dev.read_controls() {
            let show = |v: &Option<Vec<i64>>| v.as_ref().map_or("-".into(), |v| format!("{v:?}"));
            println!(
                "  {:<11} cur {:<14} min {:<14} max {:<14} def {:<10} {}",
                s.id(), show(&s.cur), show(&s.min), show(&s.max), show(&s.def),
                if s.can_set() { "" } else { "(read-only)" }
            );
        }
        for c in &dev.profile().controls {
            if !dev.supports(c) {
                continue;
            }
            match dev.read_profile(c) {
                Ok(w) => println!("  {:<11} {} (wire {w})", c.id, c.display_text(w)),
                Err(e) => println!("  {:<11} error: {e}", c.id),
            }
        }
    }

    fn standard(id: &str) -> Option<&'static StandardControl> {
        StandardControl::by_id(id)
    }

    fn get(platform: &Native, infos: &[DeviceInfo], id: &str) -> i32 {
        if let Some(c) = standard(id) {
            let Some(dev) = open_first(platform, infos, |d| d.available_controls().contains(c)) else {
                return fail(&format!("no connected camera has '{id}'"));
            };
            return match dev.read(c, Query::Cur) {
                Ok(v) => { println!("{id} = {v:?}"); 0 }
                Err(e) => fail(&format!("{id}: {e}")),
            };
        }
        let Some(dev) = open_first(platform, infos, |d| d.profile().control(id).is_some_and(|c| d.supports(c))) else {
            return fail(&format!("no connected camera has control '{id}'"));
        };
        let c = dev.profile().control(id).expect("checked").clone();
        match dev.read_profile(&c) {
            Ok(w) => { println!("{id} = {}  (wire {w})", c.display_text(w)); 0 }
            Err(e) => fail(&format!("{id}: {e}")),
        }
    }

    fn set(platform: &Native, infos: &[DeviceInfo], id: &str, values: &[String]) -> i32 {
        if let Some(c) = standard(id) {
            let Ok(v) = values.iter().map(|s| s.parse::<i64>()).collect::<Result<Vec<_>, _>>() else {
                return fail(&format!("values for {id} must be integers (UVC units)"));
            };
            let Some(dev) = open_first(platform, infos, |d| d.available_controls().contains(c)) else {
                return fail(&format!("no connected camera has '{id}'"));
            };
            if let Err(e) = dev.write(c, &v) {
                return fail(&format!("{id}: {e}"));
            }
            thread::sleep(Duration::from_millis(300));
            return match dev.read(c, Query::Cur) {
                Ok(v) => { println!("set  {id} = {v:?}"); 0 }
                Err(e) => fail(&format!("{id}: {e}")),
            };
        }
        let Some(dev) = open_first(platform, infos, |d| d.profile().control(id).is_some_and(|c| d.supports(c))) else {
            return fail(&format!("no connected camera has control '{id}'"));
        };
        let c = dev.profile().control(id).expect("checked").clone();
        let Some(wire) = c.wire_from_display(&values.join(" ")) else {
            return fail(&format!("cannot parse '{}' for {id}", values.join(" ")));
        };
        if let Some(w) = &c.enabled_when
            && let Some(dep) = dev.profile().control(&w.control)
            && dev.read_profile(dep).ok() != Some(w.equals)
        {
            return fail(&format!("{id} is disabled while {} != {}", dep.id, dep.display_text(w.equals)));
        }
        if let Err(e) = dev.write_profile(&c, wire) {
            return fail(&format!("{id}: {e}"));
        }
        thread::sleep(Duration::from_millis(300));
        match dev.read_profile(&c) {
            Ok(w) => { println!("set  {id} = {}  (wire {w})", c.display_text(w)); 0 }
            Err(e) => fail(&format!("{id}: {e}")),
        }
    }

    fn fail(m: &str) -> i32 {
        eprintln!("{m}");
        1
    }
}
