#version 450
layout(location = 0) in vec3 inPos;
layout(location = 1) in vec3 inColor;
layout(location = 0) out vec3 vColor;
void main() {
    float off = float(gl_InstanceIndex) * 0.5 - 0.5;
    gl_Position = vec4(inPos.x * 0.5 + off, inPos.y, inPos.z, 1.0);
    vColor = inColor;
}
