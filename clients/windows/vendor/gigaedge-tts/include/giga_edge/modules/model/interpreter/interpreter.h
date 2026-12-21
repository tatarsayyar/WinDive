#pragma once
#include "giga_edge/lib/data_reader/data_reader.h"
#include "giga_edge/lib/environment/environment.h"
#include "onnxruntime_c_api.h"
#include <cstdint>
#include <map>
#include <string>
#include <variant>
#include <vector>

namespace giga_edge {
enum class OnnxOptimizationLevel { BASIC };

class Tensor {
public:
  enum class DataType { FLOAT32, INT32, INT64 };
  Tensor(std::string name, ONNXTensorElementDataType type, std::vector<int> shape);
  int DimsNum() const { return static_cast<int>(shape_.size()); }
  int Dim(int i) const { return shape_.at(i); }
  const std::string& GetName() const { return name_; }
  DataType GetDataType() const;
  const std::vector<int>& GetShape() const { return shape_; }
  int NumElements() const;
  int Size() const;
  float* FloatData() { return std::get<std::vector<float>>(storage_).data(); }
  int* IntData() { return std::get<std::vector<int>>(storage_).data(); }
  int64_t* Int64Data() { return std::get<std::vector<int64_t>>(storage_).data(); }
  char* Data();
  ONNXTensorElementDataType Type() const { return type_; }
  void Resize(std::vector<int> shape);
private:
  std::string name_;
  ONNXTensorElementDataType type_;
  std::vector<int> shape_;
  std::variant<std::vector<float>,std::vector<int>,std::vector<int64_t>> storage_;
};
using TensorPtr = std::shared_ptr<Tensor>;

struct InterpreterParams {
  enum class InterpreterType { ONNX } type = InterpreterType::ONNX;
  struct {
    std::string use_environment;
    int intra_op_num_threads=1;
    OnnxOptimizationLevel optimization_level=OnnxOptimizationLevel::BASIC;
    bool use_ort_format=false;
    bool disable_copy_to_ram=false;
  } onnx_params;
};

class Interpreter {
public:
  Interpreter(EnvironmentPtr env, const std::filesystem::path& file, int threads);
  ~Interpreter();
  Interpreter(const Interpreter&)=delete;
  Interpreter& operator=(const Interpreter&)=delete;
  const std::vector<std::string>& InputNames() const {return input_names_;}
  const std::vector<std::string>& OutputNames() const {return output_names_;}
  TensorPtr Input(const std::string& name) const { return inputs_.at(name); }
  TensorPtr Output(const std::string& name) const { return outputs_.at(name); }
  void ResizeInput(const std::string& name, const int* shape, int rank);
  void ReallocateTensors() {} // ResizeInput owns the backing storage.
  void Invoke();
private:
  EnvironmentPtr environment_;
  OrtSession* session_ = nullptr;
  OrtMemoryInfo* memory_ = nullptr;
  std::vector<std::string> input_names_, output_names_;
  std::map<std::string, TensorPtr> inputs_, outputs_;
};
using InterpreterPtr = std::shared_ptr<Interpreter>;

InterpreterPtr MakeInterpreter(const InterpreterParams&,const std::string&,const IDataReaderPtr&,
                               const std::map<std::string, EnvironmentPtr>*);
}
