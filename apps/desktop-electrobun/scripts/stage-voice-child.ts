import { stageAppVoiceHelpers } from '@adea-ai/app-framework/voice-build'
import { writeVoiceReceipt } from '../../../tools/host/stage-voice.mjs'

const [raw] = process.argv.slice(2)
if (!raw) throw new Error('Voice staging options are required')
const options = JSON.parse(raw) as {
  appRoot: string
  outDir: string
  cacheDir: string
  mode: 'release' | 'development'
  resultPath: string
}
const result = await stageAppVoiceHelpers({
  ...options,
  env: process.env,
  log: (line) => console.log(line),
})
await writeVoiceReceipt(options.resultPath, result)
