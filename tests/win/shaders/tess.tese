#version 450
layout(triangles, equal_spacing, ccw) in;
layout(location = 0) in vec3 vColorIn[];
layout(location = 0) out vec3 vColor;
void main() {
    vec3 p = gl_TessCoord.x * gl_in[0].gl_Position.xyz
           + gl_TessCoord.y * gl_in[1].gl_Position.xyz
           + gl_TessCoord.z * gl_in[2].gl_Position.xyz;
    gl_Position = vec4(p, 1.0);
    vColor = gl_TessCoord.x * vColorIn[0] + gl_TessCoord.y * vColorIn[1] + gl_TessCoord.z * vColorIn[2];
}
