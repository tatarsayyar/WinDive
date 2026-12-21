#include "giga_edge/modules/tts/interpreter/backends/vits/acoustic/acoustic_model.h"
#include "giga_edge/modules/tts/interpreter/backends/vits/text/english.h"
#include "giga_edge/modules/tts/interpreter/backends/vits/text/morph_dict.h"
#include "giga_edge/modules/tts/interpreter/backends/vits/text/normalizer.h"
#include "giga_edge/modules/tts/interpreter/backends/vits/text/stress.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstring>
#include <fstream>
#include <set>

namespace {
using namespace giga_edge;
using namespace giga_edge::vits;

class Span final : public IMovableDataSpan {
public:
  explicit Span(std::vector<char> bytes):bytes_(std::move(bytes)){}
  std::pair<const char*,size_t> Get() override {return {bytes_.data(),bytes_.size()};}
  std::vector<char> Extract() override {return std::move(bytes_);}
private:
  std::vector<char> bytes_;
};

class SignedReader final : public IDataReader {
public:
  SignedReader(const wchar_t* root,std::string_view paths):root_(root) {
    while (!paths.empty()) {
      const auto end=paths.find('\n');
      files_.emplace(paths.substr(0,end));
      if (end==paths.npos) break;
      paths.remove_prefix(end+1);
    }
  }

  std::optional<std::string> GetPathPrefix() const override {
    const auto text=root_.u8string();
    return std::string(text.begin(),text.end());
  }

  bool Exists(const std::filesystem::path& path) override {
    return files_.contains(path.generic_string());
  }

  IMovableDataSpanPtr ReadTransientData(const std::string& name) override {
    if (!files_.contains(name)) return nullptr;
    const auto path=root_/name;
    const auto size=std::filesystem::file_size(path);
    if (size>100*1024*1024) throw std::runtime_error("Speech data file is too large");
    std::ifstream input(path,std::ios::binary);
    std::vector<char> bytes(static_cast<size_t>(size));
    if (!input.read(bytes.data(),static_cast<std::streamsize>(bytes.size()))) {
      throw std::runtime_error("A verified speech file could not be read");
    }
    return std::make_unique<Span>(std::move(bytes));
  }

  IDataSpanPtr ReadPersistentData(const std::string& name) override {
    return ReadTransientData(name);
  }
private:
  std::filesystem::path root_;
  std::set<std::string,std::less<>> files_;
};

constexpr const char* text_dir="text/ru";
constexpr const char* environment="WinDive";

class Voice {
public:
  Voice(const wchar_t* root,std::string_view paths,const OrtApi* api,OrtEnv* env)
    :reader_(std::make_shared<SignedReader>(root,paths)),
     envs_{{environment,std::make_shared<Environment>(Environment{api,env})}},
     config_(ReadVoiceConfig(reader_,"models/voice.json")) {
    if (config_.sample_rate!=24000 || config_.speakers.value_or(0)!=2 || !config_.use_question_rules) {
      throw std::runtime_error("Unexpected GigaEdge voice configuration");
    }
    StressParams stress;
    stress.environment=environment;
    // Rust has already authenticated every file. No duplicate checksum pass.
    stresser_.emplace(stress,text_dir,reader_,&envs_);
    english_=EnglishReader::Open(*reader_,std::string(text_dir)+"/english.dict",false);
    if (!english_) throw std::runtime_error("Missing official English pronunciation data");
    normalizer_.emplace(*reader_,text_dir,SentenceParams{},
      [this](std::string_view word){
        auto reading=english_->Read(word);
        return reading.empty() ? Transliterate(word) : reading;
      },
      [this](std::string_view word){return stresser_->KnowsWord(word);},
      LoadMorphWordInfo(*reader_,text_dir,false));

    AcousticParams acoustic;
    acoustic.models_path="models";
    acoustic.onnx_environment=environment;
    acoustic.threads=2;
    acoustic_.emplace(acoustic,reader_,&envs_);
  }

  using Emit=int(*)(void*, const int16_t*, size_t);

  int Render(std::string_view text,int32_t speaker,Emit emit,void* context) {
    if (speaker<0 || speaker>=config_.speakers.value() || text.size()>3800) return 1;
    acoustic_->Reset();
    bool sent=false;
    for (const auto& sentence : normalizer_->Normalize(text)) {
      const auto ready=stresser_->Prepare(sentence.text,config_.alphabet);
      acoustic_->Start(ready,speaker);
      while (!acoustic_->Finished()) {
        const auto samples=acoustic_->NextChunk();
        std::vector<int16_t> chunk;
        chunk.reserve(samples.size());
        for (float sample : samples) {
          chunk.push_back(static_cast<int16_t>(std::lround(std::clamp(sample,-1.0F,1.0F)*32767.0F)));
        }
        if (!chunk.empty()) {
          if (emit(context,chunk.data(),chunk.size())) {acoustic_->Reset();return 2;}
          sent=true;
        }
      }
      std::array<int16_t,480> silence{};
      auto pause=std::clamp(sentence.pause_after_ms,0,1000)*24;
      while (pause>0) {
        const auto count=std::min(pause,static_cast<int>(silence.size()));
        if (emit(context,silence.data(),count)) return 2;
        pause-=count;
      }
    }
    return sent ? 0 : 1;
  }
private:
  IDataReaderPtr reader_;
  std::map<std::string,EnvironmentPtr> envs_;
  VoiceConfig config_;
  std::unique_ptr<EnglishReader> english_;
  std::optional<Stresser> stresser_;
  std::optional<TextNormalizer> normalizer_;
  std::optional<AcousticModel> acoustic_;
};
}

extern "C" void* wd_edge_voice_new(const wchar_t* root,const char* files,size_t files_size,
                                   const OrtApi* api,OrtEnv* env) noexcept {
  try {return new Voice(root,std::string_view(files,files_size),api,env);}
  catch (...) {return nullptr;}
}

extern "C" void wd_edge_voice_free(void* engine) noexcept {delete static_cast<Voice*>(engine);}

extern "C" int wd_edge_voice_speak(void* engine,const char* text,size_t size,int32_t speaker,
                                  Voice::Emit emit,void* context) noexcept {
  try {return static_cast<Voice*>(engine)->Render(std::string_view(text,size),speaker,emit,context);}
  catch (...) {return 1;}
}
