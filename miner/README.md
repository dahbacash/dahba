# dahba-miner

Mines Dahba on graphics cards (and on processors, with `--threads`).

It is Kaspa's open-source miner, [tmrlvi/kaspa-miner](https://github.com/tmrlvi/kaspa-miner)
(MIT / Apache-2.0, forked at `bf361d0`), with the one step changed that Dahba's proof of work
changes: the last hash is BLAKE3 keyed with `DahbaHeavyHash` where Kaspa uses cSHAKE256. See
"Mining" in `DESIGN.md`.

## What was changed

- `src/pow/hasher.rs`: the last hash, for the processor path and for checking what a card finds.
- `plugins/opencl/resources/dahba-opencl.cl`: the same in the graphics-card kernel
  (`dahba_heavy_hash`).
- The kernel hands back its answer through a 32-bit flag, which every OpenCL has. That lets it
  run on Apple's OpenCL 1.2 as well, which is how it is tested on a Mac.
- The graphics-card loop looks for new work after every find. The original skipped that look
  after a find; on a young network, where a card finds something in nearly every run, it never
  left its first block.
- It understands the bridge's short `mining.set_extranonce` (the extra nonce alone). Dahba's bridge
  sends none, and then the miner picks the whole nonce; the original took the whole nonce to be
  the bridge's and tried only nonce 0.
- On the processor every job starts from a new random nonce. The original counted on from one
  start, so one machine's blocks had nonces close together.
- Share bookkeeping sits behind a plain lock; the original could stop on a busy moment.
- Taken out: the direct-to-node mode (it spoke the 2022 Kaspa node protocol), the dev fee that
  mined 2% of the time to a Kaspa address, the CUDA plugin and the prebuilt AMD kernels (both
  held Kaspa's hash in compiled form).

The miner takes its work from the pool bridge (`stratum-bridge`), never from the node directly.

## Build

```
cd miner
cargo build --release
```

This gives `target/release/dahba-miner` and next to it the graphics-card plugin
(`libdahbaopencl.dylib`, `libdahbaopencl.so` or `dahbaopencl.dll`). Keep the two in one folder:
the miner looks for the plugin beside itself.

It is a workspace of its own, apart from the node's, with its own `Cargo.lock` and `target`.

Nothing of OpenCL is needed to build it. The plugin looks for the system's OpenCL library when it
runs (`OpenCL.dll` on Windows, `libOpenCL.so.1` on Linux, Apple's framework on a Mac) and says so
when there is none. That is what lets the Windows and Linux programs be built on another kind of computer.

## The kit

The miner and the bridge are handed out together for Windows x64 and Linux x64, each as one
download with a README, the bridge's settings and two start scripts: https://dahba.cash/mining.
A rig runs two programs: the bridge, which has a node inside it, and the miner.

## Run

Start the node and the bridge as in `DESIGN.md` ("Mining"), without the bridge's own processor
miner, then:

```
dahba-miner --opencl-enable -a dahbamine1... -s 127.0.0.1:5555
```

- `-a` is the wallet's mining key (the app shows it under Settings). A test network also takes one
  of the wallet's private addresses; on the main network the bridge turns an address away, since
  it would be in every block the miner finds.
- `-s` is the bridge's address and stratum port.
- `--opencl-enable` uses every card of the chosen platform; `--opencl-device 0,1` picks cards,
  `--opencl-platform N` picks the platform when a machine has several.
- `-t 4` adds four processor threads.

The mining key travels to the bridge as plain text, so run the bridge on the same machine or on a
network you trust.

## Tests

```
cargo test --release -p kaspa-miner
```

`pow::heavy_hash::tests::test_heavy_hash` holds the same fixed answer as the node's own test
(`consensus/pow/src/matrix.rs`, `dahba_hash`). Every nonce a card reports is checked on the
processor before it is sent, so a wrong kernel cannot submit anything: it stops with
"Something is wrong in GPU results".

## Measured

- Apple M2 Max (OpenCL 1.2): about 140 million hashes a second, some fifty times one processor
  thread (2.8 million). On a fresh development network, through the bridge: 891 blocks in 60
  seconds, all accepted by the node, 889 confirmed in the chain.
- NVIDIA and AMD cards: not measured yet. The kernel keeps Kaspa's card-specific fast paths for
  the matrix step, which this Mac cannot run.
