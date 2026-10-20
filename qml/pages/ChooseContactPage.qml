import QtQuick 2.2
import Sailfish.Silica 1.0
import Sailfish.Contacts 1.0
import org.nemomobile.contacts 1.0

// Pick a phone number from the device's address book. The picker handles
// choosing between several numbers of one contact itself.
ContactSelectPage {
    id: root

    signal numberChosen(string number)

    //: Page title when choosing someone from the address book to start a conversation with
    //% "Choose a contact"
    title: qsTrId("whisperfish-choose-contact-page-title")
    requiredProperty: PeopleModel.PhoneNumberRequired
    searchActive: false

    onContactClicked: {
        var number = property && property.number ? String(property.number) : ""
        if (number.length === 0) {
            return
        }
        root.numberChosen(number)
        pageStack.pop()
    }
}
