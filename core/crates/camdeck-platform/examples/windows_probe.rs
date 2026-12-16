//! Hardware check for the Windows backend; see WINDOWS-TESTING.md.
//!
//! ```text
//! cargo run -p camdeck-platform --example windows_probe                       # read-only dump of every camera
//! cargo run -p camdeck-platform --example windows_probe -- set 0 brightness 60
//! cargo run -p camdeck-platform --example windows_probe -- set 0 pantilt 36000 -18000
//! cargo run -p camdeck-platform --example windows_probe -- xu-set 0 <guid> <selector> <hex bytes>
//! ```
//! Everything goes through `camdeck_core::device::Device` and its transport, so every request is paced by
//! the process-wide scheduler and every write passes the forbidden-selector guard: `xu-set` on a forbidden
//! selector is refused before it reaches the camera. The dump never writes.

#[cfg(not(windows))]
fn main() {
    eprintln!("windows_probe only does something on Windows");
}

#[cfg(windows)]
fn main() {
    use camdeck_core::backend::{Platform, Query};
    use camdeck_core::control;
    use camdeck_core::device::Device;
    use camdeck_platform::windows::WindowsPlatform;

    const QUERIES: [Query; 6] = [Query::Cur, Query::Min, Query::Max, Query::Res, Query::Def, Query::Info];
    let show = |r: Result<String, camdeck_core::backend::BackendError>| r.unwrap_or_else(|e| format!("<{e}>"));
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ");

    let args: Vec<String> = std::env::args().skip(1).collect();
    let devices = WindowsPlatform.enumerate().expect("enumerate");
    println!("{} camera(s)", devices.len());

    if let Some(command) = args.first().filter(|c| *c == "set" || *c == "xu-set") {
        let info = devices[args[1].parse::<usize>().expect("device index")].clone();
        let dev = Device::new(info.clone(), WindowsPlatform.open(&info).expect("open"));
        let t = dev.transport();
        if command == "set" {
            let c = control::ALL.iter().find(|c| c.id == args[2]).expect("control id");
            let values: Vec<i64> = args[3..].iter().map(|v| v.parse().expect("integer value")).collect();
            println!("before {}", show(dev.read(c, Query::Cur).map(|v| format!("{v:?}"))));
            println!("set    {}", show(dev.write(c, &values).map(|()| "ok".into())));
            println!("after  {}", show(dev.read(c, Query::Cur).map(|v| format!("{v:?}"))));
        } else {
            let unit = info.topology.extension_unit_by_guid(&args[2]).expect("no such XU GUID in the descriptor").id;
            let selector: u8 = args[3].parse().expect("selector");
            let data: Vec<u8> = args[4..].iter().map(|b| u8::from_str_radix(b, 16).expect("hex byte")).collect();
            println!("before {}", show(t.xu_get(unit, selector, Query::Cur, data.len()).map(|b| hex(&b))));
            println!("set    {}", show(t.xu_set(unit, selector, &data).map(|()| "ok".into())));
            println!("after  {}", show(t.xu_get(unit, selector, Query::Cur, data.len()).map(|b| hex(&b))));
        }
        return;
    }

    for (index, info) in devices.iter().enumerate() {
        println!("\n[{index}] {} {:04x}:{:04x} serial={:?}", info.name, info.vendor_id, info.product_id, info.serial_number);
        println!("    path {}", info.path);
        let t = &info.topology;
        println!("    VC interface {}  CT {:?}  PU {:?}", t.control_interface, t.camera_terminal, t.processing_unit);
        let backend = match WindowsPlatform.open(info) {
            Ok(b) => b,
            Err(e) => {
                println!("    OPEN FAILED: {e}");
                continue;
            }
        };
        let dev = Device::new(info.clone(), backend);
        let tr = dev.transport();
        for c in dev.available_controls() {
            let line: Vec<String> =
                QUERIES.iter().map(|q| format!("{q:?}={}", show(tr.standard_get(c, *q).map(|v| format!("{v:?}"))))).collect();
            println!("    {:<11} {}", c.id, line.join("  "));
        }
        for xu in &t.extension_units {
            for bit in 0..xu.bm_controls.len() * 8 {
                if xu.bm_controls[bit / 8] & (1 << (bit % 8)) == 0 {
                    continue;
                }
                let selector = bit as u8 + 1;
                let len = tr.xu_get(xu.id, selector, Query::Len, 2);
                let size = len.as_ref().ok().filter(|b| b.len() == 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
                let read = |q: Query| show(size.map_or(Ok("-".into()), |n| tr.xu_get(xu.id, selector, q, n).map(|b| hex(&b))));
                println!(
                    "    xu {} sel {selector:>2} len={} info={} cur=[{}] min=[{}] max=[{}] res=[{}] def=[{}]",
                    xu.id,
                    show(len.map(|b| hex(&b))),
                    show(tr.xu_get(xu.id, selector, Query::Info, 1).map(|b| hex(&b))),
                    read(Query::Cur),
                    read(Query::Min),
                    read(Query::Max),
                    read(Query::Res),
                    read(Query::Def),
                );
            }
        }
        // KS nodes are resolved on the first extension-unit request, so this comes after the reads.
        for xu in &t.extension_units {
            let node = tr.backend().xu_nodes().and_then(|n| n.iter().find(|n| n.unit_id == xu.id)).map(|n| n.node);
            println!("    XU unit {} {} bmControls [{}] -> KS node {node:?}", xu.id, xu.guid, hex(&xu.bm_controls));
        }
    }
}
