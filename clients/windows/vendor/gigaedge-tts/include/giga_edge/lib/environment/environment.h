#pragma once
#include <memory>
struct OrtApi;
struct OrtEnv;
namespace giga_edge {
struct Environment {
  const OrtApi* api;
  OrtEnv* env;
};
using EnvironmentPtr = std::shared_ptr<Environment>;
}
