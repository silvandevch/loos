#version 450
layout(points) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in vec3 vColorIn[];
layout(location = 0) out vec3 vColorArr[3];
void main() {
    vec2 c = gl_in[0].gl_Position.xy;
    float s = 0.4;
    int k = 0;
    gl_Position = vec4(c + vec2(-s, -s), 0.0, 1.0); vColorArr[k++] = vec3(1.0, 0.0, 0.0); EmitVertex();
    gl_Position = vec4(c + vec2(s, -s), 0.0, 1.0); vColorArr[k++] = vec3(0.0, 1.0, 0.0); EmitVertex();
    gl_Position = vec4(c + vec2(0.0, s), 0.0, 1.0); vColorArr[k++] = vec3(0.0, 0.0, 1.0); EmitVertex();
    EndPrimitive();
}
