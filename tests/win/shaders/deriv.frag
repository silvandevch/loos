#version 450
layout(location = 0) in vec2 vUv;
layout(location = 0) out vec4 outColor;
void main() { outColor = vec4(dFdx(vUv.x) * 32.0, dFdy(vUv.y) * 32.0, fwidth(vUv.x) * 32.0, 1.0); }
