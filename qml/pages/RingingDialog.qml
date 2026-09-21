
import QtQuick 2.0
import Sailfish.Silica 1.0
import Nemo.Ngf 1.0
import Nemo.DBus 2.0
import io.github.defecador.sextant 1.0

Dialog {
    id: incomingCallDialog

    Loader {
        id: caller
        asynchronous: true

        sourceComponent: Component{
            Recipient {
                app: AppState
                recipientId: calls.ringingRecipientId
            }
        }
    }

    // Mirrors CallStatus in src/model/calling.rs
    readonly property int statusIdle: 0
    readonly property int statusRinging: 1
    readonly property int statusConnecting: 2
    readonly property int statusConnected: 3
    readonly property int statusEnded: 4

    readonly property bool incoming: calls.direction === 1

    // Bindings, not Connections: `calls` notifies through snake_case signals
    // (`call_status_changed`), which Connections cannot address. Binding local
    // properties works regardless, and QML generates the change handlers.
    readonly property bool answered: calls.callStatus >= statusConnecting
    readonly property bool connected: calls.callStatus === statusConnected

    onAnsweredChanged: {
        // Once the call is answered the ringtone has to stop, or it keeps
        // playing straight through the conversation.
        if (answered) {
            ringtone.stop()
        }
    }

    onConnectedChanged: {
        if (connected) {
            // Deliberately NOT mce.callStateActive. Upstream had that line
            // commented out in favour of callStateNone, and setting it appears
            // to make the system audio policy treat this as a cellular call
            // and tear the app's streams down: on the first working test the
            // capture device closed one second after the call connected.
            // Losing proximity blanking is the lesser problem.
            mce.setCallState(mce.callStateNone)
        }
    }

    Connections {
        target: calls
        // Single-word signal names still work with Connections.
        onHungup: {
            ringtone.stop()
            mce.setCallState(mce.callStateNone)
            pageStack.pop()
        }
    }

    readonly property string contactName: caller.loaded ? getRecipientName(caller.item.e164, caller.item.externalId, caller.item.name, false) : "..."


    // Play ringtone always via ngfd
    NonGraphicalFeedback {
        id: ringtone
        event: "voip_ringtone"
        properties: [
            NgfProperty { name: "sound.filename"; value: "/usr/share/simkit/audio/ringing-tone.wav" }
        ]
    }

    Component.onCompleted: {
        // Only an incoming call rings on this device. The far end supplies the
        // ringback for an outgoing one, and ringing our own earpiece while
        // placing a call would be wrong.
        if (incoming) {
            ringtone.play()
            mce.setCallState(mce.callStateRinging)
        }
    }

    onAccepted: {
        ringtone.stop()
        // mce.setCallState(mce.callStateActive)
        mce.setCallState(mce.callStateNone)
        calls.answer()
    }

    onRejected: {
        ringtone.stop()
        mce.setCallState(mce.callStateNone)
        calls.hangup()
        pageStack.pop();
    }

    DBusInterface {
        id: mce

        // These are copied from /usr/include/mce/mode-names.h - mce-headers package
        readonly property string callStateNone: "none"
        readonly property string callStateRinging: "ringing"
        readonly property string callStateActive: "active"
        readonly property string callType: "normal"

        function setCallState(state) {
            call("req_call_state_change", [state, callType])
        }

        bus: DBus.SystemBus
        service: 'com.nokia.mce'
        path: '/com/nokia/mce/request'
        iface: 'com.nokia.mce.request'
    }


    Column {
        width: parent.width
        spacing: Theme.paddingLarge

        DialogHeader {
            id: header
            title: contactName
        }

        Label {
            text: {
                if (calls.callStatus === statusConnected) {
                    //: Shown on the call dialog once the call is answered and media flows
                    //% "Connected"
                    return qsTrId("whisperfish-call-connected")
                }
                if (calls.callStatus === statusConnecting) {
                    //: Shown on the call dialog while the media connection is being set up
                    //% "Connecting…"
                    return qsTrId("whisperfish-call-connecting")
                }
                if (!incoming) {
                    //: Shown on the call dialog while an outgoing call is ringing
                    //% "Calling…"
                    return qsTrId("whisperfish-call-outgoing")
                }
                return calls.callType == 0
                   //: Title of the dialog shown when a voice call is incoming
                   //% "Incoming voice call"
                   ? qsTrId("whisperfish-incoming-voice-call-title")
                   //: Title of the dialog shown when a video call is incoming
                   //% "Incoming video call"
                   : qsTrId("whisperfish-incoming-video-call-title")
            }
            //font.bold: true
            font.pointSize: Theme.fontSizeExtraLarge
            horizontalAlignment: Text.AlignHCenter
        }

        ButtonLayout {
            id: answerDeclineLayout
            // anchors.centerIn: parent
            width: parent.width - 2 * Theme.horizontalPageMargin
            columnSpacing: Theme.paddingLarge
            visible: opacity > 0.0
            // Answer/Decline only make sense while an incoming call is still
            // ringing; once it is answered the hang-up layout takes over.
            opacity: incoming && !answered ? 1.0 : 0.0
            Behavior on opacity { FadeAnimation {} }

            Button {
                //: Button to decline an incoming call
                //% "Decline"
                text: qsTrId("whisperfish-calling-decline")
                color: "red"
                onClicked: {
                    incomingCallDialog.reject()
                }
            }

            Button {
                //: Button to answer an incoming call
                //% "Answer"
                text: qsTrId("whisperfish-calling-answer")
                color: "green"
                onClicked: {
                    incomingCallDialog.accept()
                }
            }
        }

        ButtonLayout {
            id: hangupLayout
            // anchors.centerIn: parent
            width: parent.width - 2 * Theme.horizontalPageMargin
            columnSpacing: Theme.paddingLarge
            visible: opacity > 0.0
            // Outgoing calls can always be cancelled; incoming ones gain a
            // hang-up button once they have been answered.
            opacity: !incoming || answered ? 1.0 : 0.0
            Behavior on opacity { FadeAnimation {} }

            Button {
                //: Button to hang up/cancel an outgoing ringing call
                //% "Hang up"
                text: qsTrId("whisperfish-calling-hang-up")
                color: "red"
                onClicked: {
                    incomingCallDialog.reject()
                }
            }
        }
    }
}
