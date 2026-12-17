#version 450
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;
void main() {
    ivec2 c = gl_FragCoord.x < 32.0 ? ivec2(0, 0) : ivec2(1, 1);
    outColor = texelFetch(tex, c, 0);
}
