#version 450
layout(location = 0) in vec3 inPos;
layout(location = 1) in vec3 inColor;
layout(location = 0, xfb_buffer = 0, xfb_stride = 12) out vec3 vColor;
void main() {
    vColor = inColor;
    gl_Position = vec4(inPos, 1.0);
}
