#version 450
layout(set = 0, binding = 0) uniform usamplerBuffer tex;
layout(location = 0) out vec4 outColor;
void main() {
    uvec4 t = texelFetch(tex, 1);
    outColor = vec4(float(t.x) / 255.0, float(t.y) / 255.0, float(t.z) / 255.0, float(t.w) / 255.0);
}
