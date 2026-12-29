import esbuild from "esbuild";

declare const process: { argv: string[] };

const watch = process.argv.includes("--watch");

const options: esbuild.BuildOptions = {
    entryPoints: ["src/index.ts"],
    bundle: true,
    format: "esm",
    platform: "neutral",
    target: "es2022",
    outfile: "dist/index.mjs",
    sourcemap: true,
    minify: !watch,
    jsx: "automatic",
    external: ["@luna/*", "react", "react/jsx-runtime"]
};

if (watch) {
    const ctx = await esbuild.context(options);
    await ctx.watch();
    console.log("[PassTheAux Bridge] Watching for changes...");
} else {
    await esbuild.build(options);
    console.log("[PassTheAux Bridge] Built dist/index.mjs");
}