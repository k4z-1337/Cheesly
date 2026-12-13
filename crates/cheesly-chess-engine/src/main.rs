use cheesly_chess_engine::uci::UciEngine;

fn main() {
    let mut engine = UciEngine::new();
    engine.run_stdio_loop();
}
