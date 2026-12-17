#version 450
layout(push_constant) uniform Push { vec4 color; } pc;
layout(location = 0) out vec4 outColor;
void main() {
    if (gl_FragCoord.x < 32.0) discard;
    outColor = pc.color;
}
