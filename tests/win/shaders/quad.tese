#version 450
layout(quads, equal_spacing, ccw) in;
layout(location = 0) in vec3 vColorIn[];
layout(location = 0) out vec3 vColor;
void main() {
    float u = gl_TessCoord.x;
    float v = gl_TessCoord.y;
    vec3 p = mix(mix(gl_in[0].gl_Position.xyz, gl_in[1].gl_Position.xyz, u),
                 mix(gl_in[2].gl_Position.xyz, gl_in[3].gl_Position.xyz, u), v);
    gl_Position = vec4(p, 1.0);
    vColor = vec3(u * u, v * v, u * v);
}
