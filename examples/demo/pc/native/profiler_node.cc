// N-API 桥接：把 profiler_sdk 暴露给 Electron 主进程 / preload 脚本。
// 使用 N-API（稳定 ABI），无需针对 Electron 版本重新编译（N-API 8）。
#include <node_api.h>

#include "profiler_sdk.h"

#include <cstdint>
#include <string>
#include <vector>

namespace {

napi_value Undefined(napi_env env) {
    napi_value value;
    napi_get_undefined(env, &value);
    return value;
}

bool ReadString(napi_env env, napi_value value, std::string* out) {
    size_t len = 0;
    if (napi_get_value_string_utf8(env, value, nullptr, 0, &len) != napi_ok) {
        return false;
    }
    std::vector<char> buf(len + 1);
    size_t copied = 0;
    if (napi_get_value_string_utf8(env, value, buf.data(), buf.size(), &copied) != napi_ok) {
        return false;
    }
    out->assign(buf.data(), copied);
    return true;
}

bool ReadInt64(napi_env env, napi_value value, int64_t* out) {
    double d = 0;
    if (napi_get_value_double(env, value, &d) != napi_ok) {
        return false;
    }
    *out = static_cast<int64_t>(d);
    return true;
}

napi_value JsInit(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok) {
        return nullptr;
    }
    std::string app_name;
    if (argc < 1 || !ReadString(env, args[0], &app_name)) {
        napi_throw_type_error(env, nullptr, "init(appName): 需要一个字符串参数");
        return nullptr;
    }
    prof::Init(app_name.c_str());
    return Undefined(env);
}

napi_value JsShutdown(napi_env env, napi_callback_info) {
    prof::Shutdown();
    return Undefined(env);
}

napi_value JsBeginSync(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok) {
        return nullptr;
    }
    std::string category, name;
    if (argc < 2 || !ReadString(env, args[0], &category) || !ReadString(env, args[1], &name)) {
        napi_throw_type_error(env, nullptr, "beginSync(category, name): 需要两个字符串参数");
        return nullptr;
    }
    prof::BeginSyncSpan(category.c_str(), name.c_str());
    return Undefined(env);
}

napi_value JsEndSync(napi_env env, napi_callback_info) {
    prof::EndSyncSpan();
    return Undefined(env);
}

napi_value JsBeginAsync(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3];
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok) {
        return nullptr;
    }
    std::string category, name;
    int64_t cookie = 0;
    if (argc < 3 || !ReadString(env, args[0], &category) || !ReadString(env, args[1], &name) ||
        !ReadInt64(env, args[2], &cookie)) {
        napi_throw_type_error(env, nullptr, "beginAsync(category, name, cookie): 参数无效");
        return nullptr;
    }
    prof::BeginAsyncSpan(category.c_str(), name.c_str(), static_cast<uint64_t>(cookie));
    return Undefined(env);
}

napi_value JsEndAsync(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3];
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok) {
        return nullptr;
    }
    std::string category, name;
    int64_t cookie = 0;
    if (argc < 3 || !ReadString(env, args[0], &category) || !ReadString(env, args[1], &name) ||
        !ReadInt64(env, args[2], &cookie)) {
        napi_throw_type_error(env, nullptr, "endAsync(category, name, cookie): 参数无效");
        return nullptr;
    }
    prof::EndAsyncSpan(category.c_str(), name.c_str(), static_cast<uint64_t>(cookie));
    return Undefined(env);
}

napi_value JsCounter(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3];
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok) {
        return nullptr;
    }
    std::string category, name;
    int64_t value = 0;
    if (argc < 3 || !ReadString(env, args[0], &category) || !ReadString(env, args[1], &name) ||
        !ReadInt64(env, args[2], &value)) {
        napi_throw_type_error(env, nullptr, "counter(category, name, value): 参数无效");
        return nullptr;
    }
    prof::EmitCounter(category.c_str(), name.c_str(), value);
    return Undefined(env);
}

napi_value Init(napi_env env, napi_value exports) {
    napi_property_descriptor props[] = {
        {"init", nullptr, JsInit, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"shutdown", nullptr, JsShutdown, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"beginSync", nullptr, JsBeginSync, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"endSync", nullptr, JsEndSync, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"beginAsync", nullptr, JsBeginAsync, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"endAsync", nullptr, JsEndAsync, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"counter", nullptr, JsCounter, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(props) / sizeof(props[0]), props);
    return exports;
}

}  // namespace

NAPI_MODULE(NODE_GYP_MODULE_NAME, Init)
