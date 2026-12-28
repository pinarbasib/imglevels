# Contributing

Contributions are welcome! Bug reports, feature suggestions, documentation improvements, and pull requests are all appreciated.

## Opening an Issue

- **Bug reports:** Include what you expected to happen, what actually happened, the command you ran, and (if possible) steps to reproduce or details about the sample images (format, bit depth, color type).
- **Feature ideas:** Briefly describe the problem you're trying to solve and how you'd expect it to work.

## Pull Requests

1. Fork the repository and create a new branch for your change.
2. Keep changes focused and add or update tests where it makes sense.
3. Before opening a PR, run:
   ```powershell
   cargo test
   ```
   If you have them installed, running `cargo fmt` and `cargo clippy` is also helpful.
4. Open a pull request with a short description of what changed and why.
