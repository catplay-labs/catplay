#[cfg(all(feature = "output-carplay", feature = "output-carlife"))]
compile_error!("select exactly one output: output-carplay or output-carlife");
#[cfg(not(any(feature = "output-carplay", feature = "output-carlife")))]
compile_error!("select one output: output-carplay or output-carlife");

fn main() {}
