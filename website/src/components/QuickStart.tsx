import { useEffect, useRef, useState } from 'react'

import { DPC_APK_URL, INSTALL } from '../data/site'
import { t } from '../i18n'

type CopyState = 'idle' | 'copied' | 'failed'

function CopyButton({ value }: { value: string }) {
  const [state, setState] = useState<CopyState>('idle')
  const resetTimer = useRef<number | null>(null)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      if (resetTimer.current !== null) window.clearTimeout(resetTimer.current)
    }
  }, [])

  const showState = (nextState: CopyState) => {
    if (!mounted.current) return
    setState(nextState)
    if (resetTimer.current !== null) window.clearTimeout(resetTimer.current)
    resetTimer.current = window.setTimeout(() => {
      setState('idle')
      resetTimer.current = null
    }, 1600)
  }

  const copy = async () => {
    if (!navigator.clipboard) {
      showState('failed')
      return
    }

    try {
      await navigator.clipboard.writeText(value)
      showState('copied')
    } catch {
      // Clipboard access can be blocked; the command is still selectable.
      showState('failed')
    }
  }

  return (
    <button type="button" className="copy" onClick={copy} data-state={state}>
      {state === 'copied'
        ? t('Copied')
        : state === 'failed'
          ? 'Copy failed - select the text and copy it manually'
          : t('Copy')}
    </button>
  )
}

export default function QuickStart() {
  return (
    <section className="section" id="install">
      <div className="wrap">
        <div className="section__head">
          <h2>{t('Build it in four commands')}</h2>
          <p>
            {t(
              'A Rust toolchain, Python 3.10 and a Linux desktop. That is the whole dependency list — libusb is vendored, so nothing has to be installed system-wide.',
            )}
          </p>
        </div>

        <div className="steps-install">
          {INSTALL.map((step, index) => (
            <div className="install" key={step.command}>
              <span className="install__num">{String(index + 1).padStart(2, '0')}</span>
              <div className="install__body">
                <p className="install__text">{t(step.text)}</p>
                <div className="codeblock">
                  <code dir="ltr" translate="no">{step.command}</code>
                  <CopyButton value={step.command} />
                </div>
              </div>
            </div>
          ))}
        </div>

        <p className="install__note" style={{ marginTop: '1.5rem' }}>
          {t(
            'Running the MDM QR flow? Grab the signed Device Owner APK, then let FlashPilot generate the provisioning QR.',
          )}{' '}
          <a href={DPC_APK_URL} className="link" rel="noreferrer">
            {t('Download flashpilot-dpc.apk')} ↧
          </a>
        </p>
      </div>
    </section>
  )
}
