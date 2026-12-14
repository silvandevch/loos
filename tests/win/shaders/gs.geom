#version 450
layout(points) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in vec3 vColorIn[];
layout(location = 0) out vec3 vColor;
void main() {
    vec2 c = gl_in[0].gl_Position.xy;
    vColor = vColorIn[0];
    gl_Position = vec4(c + vec2(-0.4, -0.4), 0.0, 1.0); EmitVertex();
    gl_Position = vec4(c + vec2(0.4, -0.4), 0.0, 1.0); EmitVertex();
    gl_Position = vec4(c + vec2(0.0, 0.4), 0.0, 1.0); EmitVertex();
    EndPrimitive();
}
