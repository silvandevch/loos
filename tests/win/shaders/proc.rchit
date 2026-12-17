#version 460
#extension GL_EXT_ray_tracing : require
layout(location = 0) rayPayloadInEXT vec4 hitValue;
hitAttributeEXT float attr;
void main() { hitValue = vec4(gl_HitTEXT, float(gl_HitKindEXT), attr, 1.0); }
