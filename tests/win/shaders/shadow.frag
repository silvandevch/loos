#version 450
layout(set = 0, binding = 0) uniform sampler2DShadow tex;
layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;
void main() {
    float r = texture(tex, vec3(vUv, 0.5));
    outColor = vec4(r, r, r, 1.0);
}
