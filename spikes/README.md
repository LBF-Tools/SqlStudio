# Spikes

Throwaway code from the planning phase, kept because milestone 0 starts from it. Not product code.

- `gpui-shell/`: window with a tree and the gpui-kit SQL editor. Writes startup time and memory to the file named in `SPIKE_OUT`, then exits.
- `fxc-shim/fxc.rs`: stand-in for the Windows SDK's `fxc.exe`, so GPUI builds without the SDK.

Build from Git Bash, inside this folder:

```sh
rustc +stable-x86_64-pc-windows-gnu --edition 2024 -O fxc-shim/fxc.rs -o fxc-shim/fxc.exe
export GPUI_FXC_PATH="$(cygpath -m "$PWD/fxc-shim/fxc.exe")"
cd gpui-shell && cargo +stable-x86_64-pc-windows-gnu build --release --target x86_64-pc-windows-gnu
```
