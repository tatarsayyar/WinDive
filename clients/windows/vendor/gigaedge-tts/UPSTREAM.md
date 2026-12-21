# GigaEdge TTS binding for WinDive

Upstream text and acoustic stages are from salute-developers/giga-edge-sdk at
2b6ffad3c4f07be7a1447f267c1e12009698c6eb under the accompanying MIT license.
The YAML configuration adapter is omitted from acoustic_model.cpp and its
header. WinDive provides the model interpreter and a reader limited to the
files in the signed package. The processing stages and their language rules
come from the SDK. Model weights and lexicons retain the licenses in the
upstream GigaEdge-Models NOTICE.

The ONNX Runtime 1.20.1 C header is used with the application’s verified
ORT v20 function table. JSON parsing uses JsonCpp 1.9.6 with its accompanying
license. The Windows build links this component statically.
