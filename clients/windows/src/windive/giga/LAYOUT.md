# GigaAM v4 streaming graph

WinDive runs the Russian CTC decoder with 160 ms of future context. The GigaAM code
and graph are from [GigaAM](https://github.com/salute-developers/GigaAM/tree/323ca6982c2238f9a7dd728e769dce09e1bcb908)
under its [MIT license](GigaAM-LICENSE). The GigaAM weights and ONNX Runtime are downloaded only when requested.

## Data in the executable

The reference CPU export uses PyTorch 2.8.0 with the GigaAM v4 CTC checkpoint,
streaming enabled, future_context_ms set to 160 and dynamic_context set to false.
The file stream.layout contains the operator graph, literal network metadata,
vocabulary, streaming state shapes and an offset table. All learned float
initializers, the mel filter bank and the window data are omitted. The remaining
float constants in graph nodes are zeros, 1, 0.25, 1e-6 and negative infinity.
The table supplies 383 tensor transfers from the verified checkpoint.
The executable contains no speech recordings or checkpoint weights.

The original source is pinned by size and SHA-256 in ../giga_source.rs.
The program reads byte ranges of this exact stored ZIP file. It never executes
Python, deserializes pickle or interprets user-supplied layouts. A different
model revision needs a new table and new hashes.

## Layout format

Windows Compression API XPRESS_HUFF expands stream.layout to 1,075,552 bytes.
Numbers are little-endian u32. For each file in FILES order, read a transfer
count followed by that many pairs of a literal and a transfer, then one final
literal. Each literal has a byte length followed by that many bytes.
Each transfer has five fields in order, op, input byte offset, count, width
and IEEE float32 scale bits. See materialize.rs.

* 0 copies count bytes, as used for the CTC head and the feature tables.
* 1 expands count binary16 values and applies the scale.
* 2 also transposes the matrix with the given input width.
* 3 gathers channels from five-value rows in the convolution kernels.
* 4 squares a single scale parameter.

The checked-in manifest pins each output to the original streaming export.
The installer compares all 13 files before making the folder available to Live.
The integration test speech_setup::tests::install_from_official_sources is opt-in.
It downloads about 486 MB into an isolated temporary directory, opens the
resulting native runtime and checks reinstallation and cleanup.

## Prepared RNN-T encoder

`rnnt.encoder` is an XPRESS_HUFF-compressed ONNX graph (662118 bytes unpacked,
SHA-256 `937b2cc55eeb9982d5cfe1e7a2baef9157c47bc988d1faebcae95264bd45c6f2`).
It contains no replacement model weights. It is usable only with the pinned
1.23.2 x64 CPU runtime and the verified v4 RNN-T streaming encoder. Other
file versions and unsupported directory encodings use the native path loader.

To regenerate, save the CPU encoder as optimized ONNX using OrtApi
SetOptimizedModelFilePath, graph level 2 and the regular encoder options.
For each learned initializer, match its raw bytes to the original ONNX
TensorProto.raw_data range. Replace the bytes with ONNX EXTERNAL location
(the original basename), offset and length. Include scalar parameters.
Only constant graph literals may remain. Check every reference against the
original tensor boundaries, then compress using Windows algorithm 4.
The 366 references can share ranges. Keep the source handle and its parent
leases until ORT has resolved them. No sidecar is created on user devices.
