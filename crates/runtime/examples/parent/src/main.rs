wit_bindgen::generate!({ path: "../../wit", world: "task-host", generate_all });

use fungi::runtime::tasks;
use futures_util::future::join;

fn main() -> Result<(), String> {
    wit_bindgen::block_on(async {
        let spawned = tasks::spawn(
            "/demo/task-example-child.wasm".into(),
            vec!["hello".into()],
            None,
        )
        .await
        .map_err(|error| format!("spawn child: {}", error.name()))?;

        let (out, err) = join(spawned.stdout.collect(), spawned.stderr.collect()).await;
        print!("{}", String::from_utf8_lossy(&out));
        eprint!("{}", String::from_utf8_lossy(&err));
        match spawned.child.wait().await {
            tasks::ExitStatus::Exited(0) => Ok(()),
            status => Err(format!("child ended: {status:?}")),
        }
    })
}
