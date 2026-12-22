# renew-sample-chess-rules

[Chess driver](../README.md) · [Samples](../../README.md) · [Manifest](Cargo.toml)

The 0.3.0 library implements chess positions, move generation and outcomes.
Run the rules tests or ask the terminal driver for a reference count from
the workspace root.

```sh
cargo test -p renew-sample-chess-rules
cargo run -p renew-sample-chess -- --count --depth 4
```

## Count legal move sequences

[`perft`](src/moves.rs) counts the legal sequences of a given length. The
initial position has 20, 400, 8902 and 197281 sequences at depths one through
four. The [Kiwipete example](../README.md#counting) has 97862 at depth three.
These reference counts check the rules independently of repeatability.
The slower [depth-five test](tests/perft.rs) checks 4865609 sequences.
Run it explicitly with
`cargo test -p renew-sample-chess-rules --test perft -- --ignored`.

## Continue a game

[`Board::initial`, `Board::from_fen` and `Board::to_fen`](src/board.rs)
create or restore a position. Forsyth-Edwards notation records the side to
move, castling rights, en passant square and move counters as well as the
board. The tests round-trip positions and moves and check the initial
position against its published notation.

Use [`legal`](src/moves.rs) to generate candidates, then apply a legal move.
The driver accepts coordinates such as `e2e4` or `a7a8q`. The library covers
both castling directions, en passant, four promotion choices, check,
checkmate, stalemate and the fifty-move rule. The driver plays the first
legal move without search or evaluation. The rules omit chess clocks and
repetition tracking.
