#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
import json
from pathlib import Path
import torch

state = torch.load("model.pth", map_location="cpu", weights_only=True)
Path("weights.json").write_text(json.dumps({k: v.tolist() for k, v in state.items()}, allow_nan=False))
PY
cat > predict.cpp <<'CPP'
#include "cJSON.h"
#include "lodepng.h"
#include <algorithm>
#include <fstream>
#include <iostream>
#include <iterator>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

using Vector = std::vector<float>;

Vector linear(cJSON* model, std::string layer, const Vector& input, bool relu) {
    auto weights = cJSON_GetObjectItemCaseSensitive(model, (layer + ".weight").c_str());
    auto bias = cJSON_GetObjectItemCaseSensitive(model, (layer + ".bias").c_str());
    if (!cJSON_IsArray(weights) || !cJSON_IsArray(bias) ||
        cJSON_GetArraySize(weights) != cJSON_GetArraySize(bias))
        throw std::runtime_error("invalid layer");
    Vector output;
    cJSON* row;
    cJSON_ArrayForEach(row, weights) {
        auto offset = cJSON_GetArrayItem(bias, output.size());
        if (!cJSON_IsNumber(offset) || !cJSON_IsArray(row) || cJSON_GetArraySize(row) != input.size())
            throw std::runtime_error("incompatible dimensions");
        float sum = offset->valuedouble;
        size_t i = 0;
        cJSON* weight;
        cJSON_ArrayForEach(weight, row) {
            if (!cJSON_IsNumber(weight)) throw std::runtime_error("invalid weight");
            sum += input[i++] * static_cast<float>(weight->valuedouble);
        }
        output.push_back(relu ? std::max(0.f, sum) : sum);
    }
    return output;
}

int main(int argc, char** argv) try {
    if (argc != 3) return 2;
    std::ifstream stream(argv[1]);
    std::string text(std::istreambuf_iterator<char>{stream}, {});
    std::unique_ptr<cJSON, decltype(&cJSON_Delete)> model(cJSON_Parse(text.c_str()), cJSON_Delete);
    if (!model) return 2;
    std::vector<unsigned char> pixels;
    unsigned width, height;
    if (lodepng::decode(pixels, width, height, argv[2], LCT_GREY, 8) || width != 28 || height != 28)
        return 2;
    Vector input;
    for (auto byte : pixels) input.push_back(byte / 255.f);
    auto first = linear(model.get(), "input_layer", input, true);
    auto second = linear(model.get(), "hidden_layer", first, true);
    auto logits = linear(model.get(), "output_layer", second, false);
    if (logits.size() != 10) return 2;
    std::cout << std::max_element(logits.begin(), logits.end()) - logits.begin() << '\n';
} catch (const std::exception& e) {
    std::cerr << e.what() << '\n';
    return 1;
}
CPP
gcc -O2 -c cJSON.c
g++ -std=c++17 -O2 predict.cpp lodepng.cpp cJSON.o -o cli_tool
./cli_tool weights.json image.png > prediction.txt
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
