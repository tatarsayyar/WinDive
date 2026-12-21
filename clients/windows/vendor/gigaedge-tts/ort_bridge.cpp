#include "giga_edge/modules/model/interpreter/interpreter.h"
#include "giga_edge/lib/data_reader/helpers.h"
#include <algorithm>
#include <cstring>
#include <stdexcept>

namespace giga_edge {
namespace {
void Check(const OrtApi* api, OrtStatus* status) {
  if (!status) return;
  const std::unique_ptr<OrtStatus, decltype(api->ReleaseStatus)> owned(status, api->ReleaseStatus);
  throw std::runtime_error(api->GetErrorMessage(status));
}

std::vector<int> Shape(const OrtApi* api,const OrtTensorTypeAndShapeInfo* info, bool dynamic) {
  size_t rank = 0;
  Check(api, api->GetDimensionsCount(info,&rank));
  if (rank > 8) throw std::runtime_error("Unsupported tensor rank");
  std::vector<int64_t> dims(rank);
  Check(api, api->GetDimensions(info,dims.data(),dims.size()));
  std::vector<int> result;
  for (auto n : dims) {
    if (dynamic && n < 0) n = 1;
    if (n < 0 || n > 20'000'000) throw std::runtime_error("Invalid tensor dimension");
    result.push_back(static_cast<int>(n));
  }
  return result;
}

struct Values {
  const OrtApi* api;
  std::vector<OrtValue*> objects;
  ~Values() { for (auto* value : objects) if (value) api->ReleaseValue(value); }
};
}

std::string ToString(IDataSpan& span) { return std::string(span.View()); }

Tensor::Tensor(std::string name, ONNXTensorElementDataType type,std::vector<int> shape)
    :name_(std::move(name)),type_(type) {
  Resize(std::move(shape));
}

Tensor::DataType Tensor::GetDataType() const {
  switch(type_) {
    case ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: return DataType::FLOAT32;
    case ONNX_TENSOR_ELEMENT_DATA_TYPE_INT32: return DataType::INT32;
    case ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64: return DataType::INT64;
    default: throw std::runtime_error("Unsupported tensor type");
  }
}

int Tensor::NumElements() const {
  int count=1;
  for (int dim : shape_) {
    if (dim<0 || dim>20'000'000 || count>20'000'000/std::max(1,dim)) {
      throw std::runtime_error("Tensor exceeds speech limit");
    }
    count *= dim;
  }
  return count;
}

int Tensor::Size() const {
  return NumElements() * (GetDataType()==DataType::INT64 ? sizeof(int64_t) : sizeof(float));
}

char* Tensor::Data() {
  return std::visit([](auto& samples){return reinterpret_cast<char*>(samples.data());},storage_);
}

void Tensor::Resize(std::vector<int> shape) {
  shape_ = std::move(shape);
  const auto count = static_cast<size_t>(NumElements());
  switch(GetDataType()) {
    case DataType::FLOAT32:
      if (!std::holds_alternative<std::vector<float>>(storage_)) storage_ = std::vector<float>();
      std::get<std::vector<float>>(storage_).resize(count);
      break;
    case DataType::INT32:
      if (!std::holds_alternative<std::vector<int>>(storage_)) storage_ = std::vector<int>();
      std::get<std::vector<int>>(storage_).resize(count);
      break;
    case DataType::INT64:
      if (!std::holds_alternative<std::vector<int64_t>>(storage_)) storage_ = std::vector<int64_t>();
      std::get<std::vector<int64_t>>(storage_).resize(count);
      break;
  }
}

Interpreter::Interpreter(EnvironmentPtr env,const std::filesystem::path& model,int threads)
    :environment_(std::move(env)) {
  const auto* api=environment_->api;
  OrtSessionOptions* raw_options=nullptr;
  Check(api,api->CreateSessionOptions(&raw_options));
  const std::unique_ptr<OrtSessionOptions,decltype(api->ReleaseSessionOptions)> options(raw_options,api->ReleaseSessionOptions);
  Check(api,api->SetIntraOpNumThreads(raw_options,std::clamp(threads,1,2)));
  Check(api,api->SetSessionGraphOptimizationLevel(raw_options,ORT_ENABLE_BASIC));
  Check(api,api->DisableCpuMemArena(raw_options));
  OrtSession* raw_session=nullptr;
  Check(api,api->CreateSession(environment_->env,model.c_str(),raw_options,&raw_session));
  std::unique_ptr<OrtSession,decltype(api->ReleaseSession)> session(raw_session,api->ReleaseSession);
  OrtMemoryInfo* raw_memory=nullptr;
  Check(api,api->CreateCpuMemoryInfo(OrtDeviceAllocator,OrtMemTypeDefault,&raw_memory));
  std::unique_ptr<OrtMemoryInfo,decltype(api->ReleaseMemoryInfo)> memory(raw_memory,api->ReleaseMemoryInfo);
  OrtAllocator* allocator=nullptr;
  Check(api,api->GetAllocatorWithDefaultOptions(&allocator));
  const auto describe=[&](bool input, std::vector<std::string>& names,std::map<std::string,TensorPtr>& tensors) {
    size_t count=0;
    Check(api,input ? api->SessionGetInputCount(raw_session,&count) : api->SessionGetOutputCount(raw_session,&count));
    for (size_t i=0;i<count;++i) {
      char* name=nullptr;
      Check(api,input ? api->SessionGetInputName(raw_session,i,allocator,&name)
                     : api->SessionGetOutputName(raw_session,i,allocator,&name));
      const auto free_name=[&](char* value){allocator->Free(allocator,value);};
      const std::unique_ptr<char,decltype(free_name)> scoped_name(name,free_name);
      OrtTypeInfo* raw_type=nullptr;
      Check(api,input ? api->SessionGetInputTypeInfo(raw_session,i,&raw_type)
                     : api->SessionGetOutputTypeInfo(raw_session,i,&raw_type));
      const std::unique_ptr<OrtTypeInfo,decltype(api->ReleaseTypeInfo)> type(raw_type,api->ReleaseTypeInfo);
      const OrtTensorTypeAndShapeInfo* info=nullptr;
      Check(api,api->CastTypeInfoToTensorInfo(raw_type,&info));
      if (!info) throw std::runtime_error("A model entry is not a tensor");
      ONNXTensorElementDataType elem;
      Check(api,api->GetTensorElementType(info,&elem));
      names.emplace_back(name);
      tensors.emplace(names.back(),std::make_shared<Tensor>(name,elem,Shape(api,info,true)));
    }
  };
  describe(true,input_names_,inputs_);
  describe(false,output_names_,outputs_);
  session_=session.release();
  memory_=memory.release();
}

Interpreter::~Interpreter() {
  const auto* api=environment_->api;
  if (session_) api->ReleaseSession(session_);
  if (memory_) api->ReleaseMemoryInfo(memory_);
}

void Interpreter::ResizeInput(const std::string& name,const int* shape,int rank) {
  if (rank<0 || rank>8) throw std::runtime_error("Unexpected tensor rank");
  Input(name)->Resize(rank ? std::vector<int>(shape,shape+rank) : std::vector<int>());
}

void Interpreter::Invoke() {
  const auto* api=environment_->api;
  Values ins{api,{}}, outs{api,std::vector<OrtValue*>(output_names_.size(),nullptr)};
  std::vector<const OrtValue*> values;
  std::vector<const char*> input_names,output_names;
  for (const auto& name : input_names_) {
    const auto t=Input(name);
    const std::vector<int64_t> dims(t->GetShape().begin(),t->GetShape().end());
    OrtValue* value=nullptr;
    Check(api,api->CreateTensorWithDataAsOrtValue(memory_,t->Data(),t->Size(),dims.data(),dims.size(),t->Type(),&value));
    ins.objects.push_back(value);
    values.push_back(value);
    input_names.push_back(name.c_str());
  }
  for (const auto& name : output_names_) output_names.push_back(name.c_str());
  Check(api,api->Run(session_,nullptr,input_names.data(),values.data(),values.size(),
                    output_names.data(),output_names.size(),outs.objects.data()));
  for (size_t i=0;i<outs.objects.size();++i) {
    const auto output=Output(output_names_[i]);
    OrtTensorTypeAndShapeInfo* info=nullptr;
    Check(api,api->GetTensorTypeAndShape(outs.objects[i],&info));
    const std::unique_ptr<OrtTensorTypeAndShapeInfo,decltype(api->ReleaseTensorTypeAndShapeInfo)>
      shape(info,api->ReleaseTensorTypeAndShapeInfo);
    output->Resize(Shape(api,info,false));
    void* data=nullptr;
    Check(api,api->GetTensorMutableData(outs.objects[i],&data));
    if (output->Size()) std::memcpy(output->Data(),data,output->Size());
  }
}

InterpreterPtr MakeInterpreter(const InterpreterParams& params,const std::string& model,const IDataReaderPtr& reader,
                               const std::map<std::string,EnvironmentPtr>* envs) {
  const auto prefix=reader->GetPathPrefix();
  if (!prefix || !envs || model.find_first_of("/\\:")!=std::string::npos || params.onnx_params.use_ort_format) {
    throw std::runtime_error("Invalid speech model location");
  }
  const auto path=std::filesystem::u8path(*prefix)/model;
  return std::make_shared<Interpreter>(envs->at(params.onnx_params.use_environment),path,params.onnx_params.intra_op_num_threads);
}
} // namespace giga_edge
