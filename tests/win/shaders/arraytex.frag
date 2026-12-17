#version 450
layout(set = 0, binding = 0) uniform sampler2DArray tex;
layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;
void main() {
    float layer = gl_FragCoord.x < 32.0 ? 0.0 : 1.0;
    outColor = texture(tex, vec3(vUv, layer));
}
