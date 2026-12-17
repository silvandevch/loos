#version 450
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;
void main() {
    ivec2 s = textureSize(tex, 0);
    outColor = vec4(float(s.x) * 0.25, float(s.y) * 0.25, 0.0, 1.0);
}
