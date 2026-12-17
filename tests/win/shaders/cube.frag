#version 450
layout(set = 0, binding = 0) uniform samplerCube tex;
layout(location = 0) in vec3 vDir;
layout(location = 0) out vec4 outColor;
void main() { outColor = texture(tex, vDir); }
