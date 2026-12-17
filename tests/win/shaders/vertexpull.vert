#version 450
layout(set = 0, binding = 0) buffer Verts { float v[9]; } b;
layout(location = 0) out vec3 vColor;
void main() {
    uint i = gl_VertexIndex * 3u;
    gl_Position = vec4(b.v[i], b.v[i + 1u], b.v[i + 2u], 1.0);
    vColor = vec3(0.0, 1.0, 0.0);
}
