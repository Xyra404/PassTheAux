import esbuild from "esbuild";
import { pluginBuildOptions } from "luna/build";

declare const process: { argv: string[] };

const watch = process.argv.includes("--watch");

const options: esbuild.BuildOptions = await pluginBuildOptions(".", {
    entryPoints: ["src/index.ts"],
    outfile: "dist/index.mjs",
    sourcemap: true,
    minify: !watch,
});

if (watch) {
    const ctx = await esbuild.context(options);
    await ctx.watch();
    console.log("[PassTheAux Bridge] Watching for changes...");
} else {
    await esbuild.build(options);
    console.log("[PassTheAux Bridge] Built dist/index.mjs");
}