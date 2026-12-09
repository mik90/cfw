fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let total = epoll_foreign_input::run(&[3, 4, 5])?;
    println!("accumulated {total}");
    Ok(())
}
