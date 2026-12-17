#version 450
#extension GL_EXT_multiview : enable
layout(location = 0) in vec3 inPos;
layout(location = 0) out vec3 vColor;
void main() {
    vColor = gl_ViewIndex == 0 ? vec3(1.0, 0.0, 0.0) : vec3(0.0, 1.0, 0.0);
    gl_Position = vec4(inPos, 1.0);
}
