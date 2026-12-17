#!/bin/sh
# Rebuilds every SPIR-V blob beside its source. Run from this directory with
# GLSLC pointing at the pinned compiler.
set -e
"$GLSLC" -O mesh.vert -o mesh_static.vert.spv
"$GLSLC" -O -DSKINNED mesh.vert -o mesh_skinned.vert.spv
"$GLSLC" -O -DOUTLINE mesh.vert -o outline_static.vert.spv
"$GLSLC" -O -DOUTLINE -DSKINNED mesh.vert -o outline_skinned.vert.spv
"$GLSLC" -O lit.frag -o lit.frag.spv
"$GLSLC" -O depth.frag -o depth.frag.spv
"$GLSLC" -O -DNORMALS depth.frag -o prepass.frag.spv
"$GLSLC" -O outline.frag -o outline.frag.spv
"$GLSLC" -O fullscreen.vert -o fullscreen.vert.spv
"$GLSLC" -O sky.frag -o sky.frag.spv
"$GLSLC" -O resolve.frag -o resolve.frag.spv
"$GLSLC" -O debug_line.vert -o debug_line.vert.spv
"$GLSLC" -O debug_line.frag -o debug_line.frag.spv
"$GLSLC" -O billboard.vert -o billboard.vert.spv
"$GLSLC" -O billboard.frag -o billboard.frag.spv
"$GLSLC" -O clear.frag -o clear.frag.spv
"$GLSLC" -O billboard_scene.vert -o billboard_scene.vert.spv
"$GLSLC" -O billboard_scene.frag -o billboard_scene.frag.spv
"$GLSLC" -O -DDEPTH_ONLY mesh.vert -o depth_static.vert.spv
"$GLSLC" -O -DDEPTH_ONLY -DSKINNED mesh.vert -o depth_skinned.vert.spv
