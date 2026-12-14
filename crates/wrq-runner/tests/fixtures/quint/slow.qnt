// A small bounded model: x counts up one state per level.
// The Quint twin of `Long.tla` in `docker_tla.rs`; the Docker test follows its records through pause and resume.
module slow {
  var x: int

  action init = x' = 0
  action step = all { x < 1000, x' = x + 1 }

  val NonNegative = x >= 0
}
