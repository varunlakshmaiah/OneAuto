// SPDX-License-Identifier: GPL-3.0-or-later
fn main() {
    let files = ["proto/common.proto", "proto/control.proto", "proto/av.proto", "proto/sensor.proto", "proto/nav.proto", "proto/media_status.proto", "proto/bluetooth.proto", "proto/wireless.proto"];
    let fds = protox::compile(files, ["proto"]).expect("compile protos");
    prost_build::Config::new().compile_fds(fds).expect("generate Rust");
    println!("cargo:rerun-if-changed=proto");
}
