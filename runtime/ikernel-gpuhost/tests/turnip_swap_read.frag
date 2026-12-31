#version 450
layout(input_attachment_index = 0, binding = 0) uniform subpassInput own;
layout(location = 0) out vec4 o;
void main() { o = subpassLoad(own) + vec4(0.0, 0.2, 0.0, 0.0); }
