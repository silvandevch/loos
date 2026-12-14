#version 450
layout(location = 0) in vec3 inPos;
layout(location = 0) out vec2 vUv;
void main() { gl_Position = vec4(inPos, 1.0); vUv = inPos.xy * 0.5 + 0.5; }
