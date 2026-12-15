use scriptorium_core::{Input, Options, Result, compile};

fn main() -> Result<()> {
    let source = std::env::args_os().nth(1).ok_or("expected an input path")?;
    let publication = compile(Input::load(source)?, &Options::default())?;
    for warning in &publication.warnings {
        eprintln!("{warning}");
    }
    print!("{}", publication.html()?);
    Ok(())
}
