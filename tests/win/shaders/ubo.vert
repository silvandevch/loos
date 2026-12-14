#version 450
layout(set = 0, binding = 0) uniform UBO { mat4 mvp; vec4 color; } ubo;
layout(location = 0) in vec3 inPos;
layout(location = 0) out vec4 vColor;
void main() { gl_Position = ubo.mvp * vec4(inPos, 1.0); vColor = ubo.color; }
