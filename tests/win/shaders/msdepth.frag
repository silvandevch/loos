#version 450
layout(push_constant) uniform Push { vec4 color; } pc;
layout(location = 0) out vec4 outColor;
void main() { gl_FragDepth = 0.25; outColor = pc.color; }
