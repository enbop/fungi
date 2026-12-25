use std::{env, io};

fn main() -> io::Result<()> {
    let mut args = env::args();
    let program = args.next().unwrap_or_default();
    if let Some(arg) = args.next() {
        if arg == "--read" {
            assert!(env::var_os("PARENT_ONLY").is_none());
            let text = std::fs::read_to_string("/data/input.txt")?;
            print!("{text}");
            return Ok(());
        }
        if arg == "--fail" {
            eprintln!("child error");
            std::process::exit(7);
        }
        println!("{program} {arg}");
    } else {
        io::copy(&mut io::stdin().lock(), &mut io::stdout().lock())?;
    }
    Ok(())
}
