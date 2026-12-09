fn main() {
    let result = (|| {
        if let Some((request, event_pipe)) = planner_runtime::worker::arguments()? {
            planner_runtime::worker::worker_main(&request, &event_pipe)?;
        }
        Ok::<_, planner_runtime::Error>(())
    })();
    if let Err(error) = result {
        eprintln!("planner-worker: {error}");
        std::process::exit(1);
    }
}
